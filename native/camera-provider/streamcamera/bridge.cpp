// SPDX-License-Identifier: Apache-2.0

#include "bridge.h"

#include <algorithm>
#include <array>
#include <cerrno>
#include <climits>
#include <fcntl.h>
#include <limits>
#include <poll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <utility>

namespace pengudroid::camera::bridge {
namespace {

using Clock = std::chrono::steady_clock;
using namespace std::chrono_literals;

constexpr uint32_t kMagic = 0x31434450;  // PDC1 in little endian.
constexpr size_t kModeBytes = 20;
constexpr size_t kTimestampBytes = 8;
constexpr auto kCommandTimeout = 500ms;
constexpr auto kStartTimeout = 3s;
constexpr auto kFrameWait = 150ms;
constexpr auto kIdleTimeout = 2s;
constexpr auto kFocusGrace = 10s;

enum class Op : uint32_t {
    List = 1, Start, Next, Stop,
    Modes, Ok, Pixels, NoFrame, Lost, Rejected, Suspended, Check, FocusPaused, Resume,
};

struct Packet {
    Op op;
    std::vector<uint8_t> bytes;
};

bool isAnonymousUnixStream(int fd) {
    sockaddr_un local{}, peer{};
    socklen_t localSize = sizeof(local), peerSize = sizeof(peer);
    int type = 0;
    socklen_t typeSize = sizeof(type);
    const auto unnamed = offsetof(sockaddr_un, sun_path);
    return fd >= 0 &&
            getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &typeSize) == 0 && type == SOCK_STREAM &&
            getsockname(fd, reinterpret_cast<sockaddr*>(&local), &localSize) == 0 &&
            getpeername(fd, reinterpret_cast<sockaddr*>(&peer), &peerSize) == 0 &&
            local.sun_family == AF_UNIX && peer.sun_family == AF_UNIX &&
            localSize == unnamed && peerSize == unnamed && fcntl(fd, F_SETFD, FD_CLOEXEC) == 0;
}

int waitIo(int fd, short events, Clock::time_point deadline, int wake = -1) {
    while (true) {
        const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(deadline - Clock::now());
        if (remaining <= 0ms) return 0;
        pollfd entries[] = {{fd, events, 0}, {wake, POLLIN, 0}};
        const int ret = poll(entries, wake < 0 ? 1 : 2,
                             static_cast<int>(std::min<int64_t>(remaining.count(), INT_MAX)));
        if (ret < 0 && errno == EINTR) continue;
        if (ret <= 0) return ret;
        if (entries[1].revents) {
            uint64_t count;
            if (read(wake, &count, sizeof(count)) == sizeof(count)) return 2;
            if (errno == EINTR) continue;
            return -1;
        }
        // A read must see EOF even when poll reports only POLLHUP.
        if (entries[0].revents & (events | POLLHUP)) return 1;
        return -1;
    }
}

bool receive(int fd, uint8_t* bytes, size_t size, Clock::time_point deadline) {
    while (size) {
        if (waitIo(fd, POLLIN, deadline) != 1) return false;
        const auto got = recv(fd, bytes, size, MSG_DONTWAIT);
        if (got < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) continue;
        if (got <= 0) return false;
        bytes += got;
        size -= static_cast<size_t>(got);
    }
    return true;
}

bool sendBytes(int fd, const uint8_t* bytes, size_t size, Clock::time_point deadline) {
    while (size) {
        if (waitIo(fd, POLLOUT, deadline) != 1) return false;
        const auto sent = send(fd, bytes, size, MSG_DONTWAIT | MSG_NOSIGNAL);
        if (sent < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) continue;
        if (sent <= 0) return false;
        bytes += sent;
        size -= static_cast<size_t>(sent);
    }
    return true;
}

void put32(uint8_t* bytes, uint32_t word) {
    for (unsigned i = 0; i < 4; ++i) bytes[i] = static_cast<uint8_t>(word >> (8 * i));
}

uint32_t get32(const uint8_t* bytes) {
    uint32_t word = 0;
    for (unsigned i = 0; i < 4; ++i) word |= static_cast<uint32_t>(bytes[i]) << (8 * i);
    return word;
}

std::array<uint8_t, kModeBytes> encode(const Mode& mode) {
    std::array<uint8_t, kModeBytes> bytes{};
    put32(bytes.data(), mode.width);
    put32(bytes.data() + 4, mode.height);
    put32(bytes.data() + 8, mode.fps);
    put32(bytes.data() + 12, static_cast<uint32_t>(mode.facing));
    put32(bytes.data() + 16, mode.orientation);
    return bytes;
}

Mode decode(const uint8_t* bytes) {
    return {get32(bytes), get32(bytes + 4), get32(bytes + 8),
            static_cast<Facing>(get32(bytes + 12)), get32(bytes + 16)};
}

bool writePacket(int fd, Op op, Clock::time_point deadline, const uint8_t* first = nullptr,
                 size_t count = 0, const uint8_t* second = nullptr, size_t rest = 0) {
    uint8_t header[12];
    put32(header, kMagic);
    put32(header + 4, static_cast<uint32_t>(op));
    put32(header + 8, static_cast<uint32_t>(count + rest));
    return sendBytes(fd, header, sizeof(header), deadline) &&
            sendBytes(fd, first, count, deadline) && sendBytes(fd, second, rest, deadline);
}

std::optional<std::pair<Op, size_t>> readHeader(int fd, Clock::time_point deadline) {
    uint8_t header[12];
    if (!receive(fd, header, sizeof(header), deadline) || get32(header) != kMagic) return std::nullopt;
    return std::make_pair(static_cast<Op>(get32(header + 4)), get32(header + 8));
}

std::optional<Packet> readPacket(int fd, size_t max, Clock::time_point deadline) {
    const auto header = readHeader(fd, deadline);
    if (!header || header->second > max) return std::nullopt;
    const auto [op, size] = *header;
    Packet reply{op, std::vector<uint8_t>(size)};
    if (!receive(fd, reply.bytes.data(), size, deadline)) return std::nullopt;
    return reply;
}

bool uniqueFacings(const std::vector<Mode>& modes) {
    return modes.size() <= 2 && (modes.size() < 2 || modes[0].facing != modes[1].facing);
}

}  // namespace

bool Mode::operator==(const Mode& other) const {
    return width == other.width && height == other.height && fps == other.fps &&
            facing == other.facing && orientation == other.orientation;
}

bool validMode(const Mode& m) {
    return m.width >= 2 && m.width <= 1280 && m.width % 2 == 0 &&
            m.height >= 2 && m.height <= 960 && m.height % 2 == 0 &&
            m.fps > 0 && m.fps <= 60 &&
            (m.facing == Facing::Front || m.facing == Facing::Rear) &&
            m.orientation <= 270 && m.orientation % 90 == 0;
}

size_t frameBytes(const Mode& mode) {
    return validMode(mode) ? static_cast<size_t>(mode.width) * mode.height * 3 / 2 : 0;
}

Client::Client(int fd) : fd_(fd) {
    if (!isAnonymousUnixStream(fd_)) disconnect();
}

Client::~Client() {
    disconnect();
}

void Client::disconnect() {
    if (fd_ >= 0) close(fd_);
    fd_ = -1;
    active_.reset();
}

std::optional<std::vector<Mode>> Client::list() {
    std::lock_guard lock(mutex_);
    const auto deadline = Clock::now() + kStartTimeout;
    const auto reply = fd_ >= 0 && writePacket(fd_, Op::List, deadline) ?
            readPacket(fd_, 2 * kModeBytes, deadline) : std::nullopt;
    if (reply && reply->op == Op::Modes && reply->bytes.size() % kModeBytes == 0) {
        std::vector<Mode> result;
        for (size_t i = 0; i < reply->bytes.size(); i += kModeBytes) {
            result.push_back(decode(reply->bytes.data() + i));
        }
        if (uniqueFacings(result) && std::all_of(result.begin(), result.end(), validMode)) return result;
    }
    disconnect();
    return std::nullopt;
}

bool Client::start(const Mode& mode) {
    std::lock_guard lock(mutex_);
    if (fd_ < 0 || active_ || !validMode(mode)) return false;
    const auto deadline = Clock::now() + kStartTimeout;
    const auto bytes = encode(mode);
    const auto reply = writePacket(fd_, Op::Start, deadline, bytes.data(), bytes.size()) ?
            readPacket(fd_, 0, deadline) : std::nullopt;
    if (reply && reply->op == Op::Ok) {
        active_ = mode;
        return true;
    }
    if (!reply || (reply->op != Op::Rejected && reply->op != Op::Suspended &&
                   reply->op != Op::FocusPaused)) disconnect();
    return false;
}

std::optional<Frame> Client::nextFrame(const Mode& mode, std::chrono::milliseconds timeout) {
    if (timeout <= 0ms) return std::nullopt;
    const auto deadline = Clock::now() + std::min(timeout, kCommandTimeout);
    std::unique_lock lock(mutex_, std::defer_lock);
    if (!lock.try_lock_until(deadline) || fd_ < 0 || !active_ || !(*active_ == mode)) return std::nullopt;

    const auto size = frameBytes(mode);
    const auto reply = writePacket(fd_, Op::Next, deadline) ? readHeader(fd_, deadline) : std::nullopt;
    if (reply && reply->first == Op::Pixels && reply->second == size + kTimestampBytes) {
        uint8_t timestamp[kTimestampBytes];
        if (receive(fd_, timestamp, sizeof(timestamp), deadline)) {
            const uint64_t stamp = get32(timestamp) | (static_cast<uint64_t>(get32(timestamp + 4)) << 32);
            if (stamp && stamp <= static_cast<uint64_t>(std::numeric_limits<int64_t>::max())) {
                Frame frame{static_cast<int64_t>(stamp), std::vector<uint8_t>(size)};
                if (receive(fd_, frame.i420.data(), size, deadline)) return frame;
            }
        }
    }
    if (reply && reply->second == 0) {
        if (reply->first == Op::NoFrame) return std::nullopt;
        if (reply->first == Op::Lost || reply->first == Op::Suspended) {
            active_.reset();
            return std::nullopt;
        }
    }
    disconnect();
    return std::nullopt;
}

void Client::stop(const Mode& mode) {
    std::lock_guard lock(mutex_);
    if (fd_ < 0 || !active_ || !(*active_ == mode)) return;
    const auto deadline = Clock::now() + kCommandTimeout;
    const auto reply = writePacket(fd_, Op::Stop, deadline) ?
            readPacket(fd_, 0, deadline) : std::nullopt;
    if (!reply || reply->op != Op::Ok) disconnect();
    active_.reset();
}

Foreground::Foreground() : wake_(eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK)) {}

Foreground::~Foreground() {
    if (valid()) close(wake_);
}

bool Foreground::set(bool active, bool visible) {
    if (!valid()) return false;
    const auto previous = generation_.load();
    const unsigned state = !visible ? 0u : active ? 1u : 2u;
    if ((previous & 3u) == state) return true;
    // The UI thread is the sole writer. Even a hide/show that happens
    // entirely inside a driver call must not restore an old preview.
    const auto epoch = (previous >> 32) + (visible ? 0u : 1u);
    generation_.store((epoch << 32) | (uint32_t(previous + 4) & ~3u) | state);
    if (state == 1) return true;
    const uint64_t one = 1;
    ssize_t result;
    do {
        result = write(wake_, &one, sizeof(one));
    } while (result < 0 && errno == EINTR);
    return result == sizeof(one) || (result < 0 && errno == EAGAIN);
}

bool serve(int fd, Backend& camera, Foreground* foreground) {
    struct Guard {
        int fd;
        Backend& camera;
        ~Guard() {
            if (fd >= 0) close(fd);
            camera.stop();
        }
    } guard{fd, camera};
    if (!isAnonymousUnixStream(fd) || (foreground && !foreground->valid())) return false;

    const auto modes = camera.modes();
    if (!uniqueFacings(modes) || !std::all_of(modes.begin(), modes.end(), validMode)) return false;
    std::vector<uint8_t> inventory;
    for (const auto& mode : modes) {
        const auto encoded = encode(mode);
        inventory.insert(inventory.end(), encoded.begin(), encoded.end());
    }

    std::optional<Mode> active;
    const auto generation = [&] { return foreground ? foreground->generation_.load() : 1u; };
    uint64_t started = 0;
    std::optional<Mode> paused;
    Clock::time_point retryUntil;
    // A retry is tied to one stream and one continuously visible page.
    // Grant changes alone never open the sensor: only the worker consuming
    // an outstanding repeating request may issue RESUME.
    const auto pause = [&](const Mode& mode) {
        paused = mode;
        retryUntil = Clock::now() + kFocusGrace;
    };
    const auto interruption = [&] {
        const auto now = generation();
        if (paused && (now & 3u) && (now >> 32) == (started >> 32) && Clock::now() < retryUntil)
            return Op::FocusPaused;
        paused.reset();
        return Op::Suspended;
    };
    const auto interrupted = [&] {
        if (!started || generation() == started) return false;
        if (active) {
            pause(*active);
            camera.stop();
            active.reset();
        }
        return true;
    };
    Clock::time_point captureDeadline;
    while (true) {
        // No camera is open in the indefinitely idle state. While running,
        // lack of capture requests revokes physical acquisition after 2 s.
        if (active) {
            const int ready = waitIo(fd, POLLIN, captureDeadline, foreground ? foreground->wake_ : -1);
            if (ready == 2) {
                interrupted();
                continue;
            }
            if (ready == 0) {
                camera.stop();
                active.reset();
                continue;
            }
            if (ready < 0) return false;
        } else {
            pollfd ready{fd, POLLIN, 0};
            int ret;
            do {
                ret = poll(&ready, 1, -1);
            } while (ret < 0 && errno == EINTR);
            if (ret < 0 || (ready.revents & POLLNVAL)) return false;
        }

        // A graceful EOF between commands differs from truncated framing.
        uint8_t probe;
        const auto peek = recv(fd, &probe, 1, MSG_PEEK | MSG_DONTWAIT);
        if (peek == 0) return true;
        if (peek < 0 && errno == EINTR) continue;
        const auto beforeRequest = generation();
        const auto request = readPacket(fd, kModeBytes, Clock::now() + kCommandTimeout);
        if (!request) return false;
        const auto reply = [&](Op op) { return writePacket(fd, op, Clock::now() + kCommandTimeout); };
        switch (request->op) {
            case Op::List:
                if (!request->bytes.empty() ||
                    !writePacket(fd, Op::Modes, Clock::now() + kCommandTimeout,
                                 inventory.data(), inventory.size())) return false;
                break;
            case Op::Start:
            case Op::Resume: {
                const bool retry = request->op == Op::Resume;
                if (request->bytes.size() != (retry ? 0 : kModeBytes)) return false;
                interrupted();
                if (retry && interruption() != Op::FocusPaused) {
                    if (!reply(Op::Suspended)) return false;
                    break;
                }
                const auto mode = retry ? *paused : decode(request->bytes.data());
                if (active || std::find(modes.begin(), modes.end(), mode) == modes.end()) {
                    if (!reply(Op::Rejected)) return false;
                    break;
                }
                if (!retry) {
                    paused.reset();
                    started = beforeRequest;
                }
                if (!(beforeRequest & 1) || beforeRequest != generation()) {
                    if (!retry && (beforeRequest & 3u)) pause(mode);
                    if (!reply(interruption())) return false;
                    break;
                }
                paused.reset();
                started = beforeRequest;
                if (camera.start(mode)) active = mode;
                captureDeadline = Clock::now() + kIdleTimeout;
                if (!reply(interrupted() ? interruption() : active ? Op::Ok : Op::Rejected)) return false;
                break;
            }
            case Op::Next: {
                if (!request->bytes.empty()) return false;
                Frame frame;
                if (active) captureDeadline = Clock::now() + kIdleTimeout;
                const auto state = !interrupted() && active ? camera.read(frame, kFrameWait) : Read::Error;
                if (interrupted()) {
                    if (!reply(interruption())) return false;
                } else if (state == Read::Timeout) {
                    if (!reply(Op::NoFrame)) return false;
                } else if (state != Read::Ready || !active || frame.timestampNs <= 0 ||
                           frame.i420.size() != frameBytes(*active)) {
                    camera.stop();
                    active.reset();
                    if (!reply(Op::Lost)) return false;
                } else {
                    uint8_t timestamp[kTimestampBytes];
                    const auto stamp = static_cast<uint64_t>(frame.timestampNs);
                    put32(timestamp, static_cast<uint32_t>(stamp));
                    put32(timestamp + 4, static_cast<uint32_t>(stamp >> 32));
                    if (!writePacket(fd, Op::Pixels, Clock::now() + kCommandTimeout,
                                     timestamp, sizeof(timestamp), frame.i420.data(),
                                     frame.i420.size())) return false;
                }
                break;
            }
            case Op::Check:
                if (!request->bytes.empty() ||
                    !reply(interrupted() ? Op::Suspended : active ? Op::Ok : Op::Lost)) return false;
                break;
            case Op::Stop:
                if (!request->bytes.empty()) return false;
                started = 0;
                paused.reset();
                camera.stop();
                active.reset();
                if (!reply(Op::Ok)) return false;
                break;
            default:
                return false;
        }
    }
}

}  // namespace pengudroid::camera::bridge
