// SPDX-License-Identifier: Apache-2.0

#include "bridge.h"

#include <algorithm>
#include <charconv>
#include <chrono>
#include <cstdio>
#include <string_view>
#include <sys/socket.h>
#include <thread>

namespace {

using namespace pengudroid::camera::bridge;
using namespace std::chrono_literals;

bool probe(Client& client, Facing facing) {
    const auto inventory = client.list();
    if (!inventory) {
        std::fputs("StreamCamera bridge: no inventory response\n", stderr);
        return false;
    }
    const auto selected = std::find_if(inventory->begin(), inventory->end(), [facing](const auto& m) {
        return m.facing == facing;
    });
    if (selected == inventory->end()) {
        std::fputs("StreamCamera bridge: requested camera is unavailable\n", stderr);
        return false;
    }
    if (!client.start(*selected)) {
        std::fputs("StreamCamera bridge: camera open failed (check permission or whether it is busy)\n", stderr);
        return false;
    }

    int frames = 0;
    int64_t previous = 0;
    // The test is explicitly requested and never stores or prints image data.
    const auto deadline = std::chrono::steady_clock::now() + 4s;
    while (frames < 3 && std::chrono::steady_clock::now() < deadline) {
        auto frame = client.nextFrame(*selected, 300ms);
        if (frame && frame->timestampNs > previous) {
            previous = frame->timestampNs;
            ++frames;
        } else if (!frame) {
            std::this_thread::sleep_for(20ms);
        }
    }
    client.stop(*selected);
    std::printf("StreamCamera %s: %ux%u @ %u fps, orientation %u, %d/3 I420 frames (%zu bytes each)\n",
                facing == Facing::Front ? "front" : "rear", selected->width, selected->height,
                selected->fps, selected->orientation, frames, frameBytes(*selected));
    return frames == 3;
}

}  // namespace

int main(int argc, char** argv) {
    const std::string_view action = argc == 3 ? argv[1] : "";
    const std::string_view argument = argc == 3 ? argv[2] : "";
    int fd = -1;
    if (action == "--serve-fd") {
        const auto ret = std::from_chars(argument.data(), argument.data() + argument.size(), fd);
        if (ret.ec != std::errc{} || ret.ptr != argument.data() + argument.size() || fd < 3) {
            std::fputs("--serve-fd requires an inherited socket fd >= 3\n", stderr);
            return 2;
        }
    } else if (action != "--probe" || (argument != "rear" && argument != "front")) {
        std::fputs("Usage: pengudroid-streamcamera-host --serve-fd FD | --probe rear|front\n", stderr);
        return 2;
    }

    auto camera = createStreamCameraBackend();
    if (!camera) {
        std::fputs("Cannot initialize libstreamcamera-compat.so.0\n", stderr);
        return 1;
    }
    if (fd >= 0) return serve(fd, *camera) ? 0 : 1;

    int sockets[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets) != 0) {
        std::perror("socketpair");
        return 1;
    }
    bool cleanExit = false;
    std::thread worker([&] { cleanExit = serve(sockets[0], *camera); });
    bool success;
    {
        Client client(sockets[1]);
        success = probe(client, argument == "front" ? Facing::Front : Facing::Rear);
    }
    worker.join();
    return success && cleanExit ? 0 : 1;
}
