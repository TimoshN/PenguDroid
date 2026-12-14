/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "../src/hostlink.h"

#include <QCoreApplication>
#include <QTemporaryDir>
#include <QtEndian>
#include <fcntl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <cstring>

namespace {
void require(bool ok, const char *what)
{
    if (!ok)
        qFatal("hostlink-test: %s", what);
}

template<typename T>
void put(QByteArray &bytes, T value)
{
    const T little = qToLittleEndian(value);
    bytes.append(reinterpret_cast<const char *>(&little), sizeof(little));
}

QByteArray wire(const QByteArray &body)
{
    QByteArray packet;
    put(packet, quint32(body.size()));
    return packet + body;
}

void writeBytes(int socket, const QByteArray &bytes)
{
    require(write(socket, bytes.constData(), bytes.size()) == bytes.size(), "write frame");
}

// Attach the fd to only the first byte of a DMA-BUF frame. The rest will
// arrive on a later read, after a no-fd message is already in the stream.
void sendFirstByte(int socket, char byte, int fd)
{
    iovec iov{&byte, 1};
    alignas(cmsghdr) char control[CMSG_SPACE(sizeof(int))] = {};
    msghdr message{};
    message.msg_iov = &iov;
    message.msg_iovlen = 1;
    message.msg_control = control;
    message.msg_controllen = sizeof(control);
    auto *header = CMSG_FIRSTHDR(&message);
    header->cmsg_level = SOL_SOCKET;
    header->cmsg_type = SCM_RIGHTS;
    header->cmsg_len = CMSG_LEN(sizeof(fd));
    std::memcpy(CMSG_DATA(header), &fd, sizeof(fd));
    require(sendmsg(socket, &message, 0) == 1, "send fragment with fd");
}
}

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    QTemporaryDir directory;
    require(directory.isValid(), "temporary dir");
    const QString path = directory.path() + QStringLiteral("/test.sock");
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    const QByteArray filename = path.toLocal8Bit();
    require(filename.size() < int(sizeof(address.sun_path)), "socket path length");
    std::memcpy(address.sun_path, filename.constData(), filename.size());
    const int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    require(listener >= 0 && bind(listener, reinterpret_cast<sockaddr *>(&address), sizeof(address)) == 0
            && listen(listener, 1) == 0, "listen");
    HostLink link;
    require(link.connectToDaemon(path, 500), "connect");
    const int peer = accept4(listener, nullptr, nullptr, SOCK_CLOEXEC);
    require(peer >= 0, "accept");
    close(listener);

    char ready[7]{};
    const auto readyLen = recv(peer, ready, sizeof(ready), MSG_WAITALL);
    require(readyLen == 7 && uchar(ready[4]) == Protocol::TagReady && ready[5] == 2, "READY v2");
    int hello = 0;
    QObject::connect(&link, &HostLink::daemonHello, [&](int version) { hello = version; });
    writeBytes(peer, wire(QByteArray("\x01\x02\x00", 3)));

    QByteArray body(1, char(Protocol::TagDmabufFrame));
    for (quint32 value : {1u, 7u, 128u, 64u, 640u, 0x34324241u, 4096u})
        put(body, value);
    put(body, quint64(Q_UINT64_C(0x0102030405060708)));
    body.append(char(1));
    const QByteArray packet = wire(body);
    int pipeFds[2];
    require(pipe2(pipeFds, O_CLOEXEC) == 0 && write(pipeFds[1], "X", 1) == 1, "fd marker");
    close(pipeFds[1]);
    sendFirstByte(peer, packet[0], pipeFds[0]);
    close(pipeFds[0]);
    QCoreApplication::processEvents();
    GuestFrame frame;
    require(hello == 2 && !link.takePendingFrame(&frame), "HELLO did not consume the fragmented frame's fd");
    writeBytes(peer, packet.mid(1, 23));
    QCoreApplication::processEvents();
    require(!link.takePendingFrame(&frame), "partial frame not yet delivered");
    writeBytes(peer, packet.mid(24));
    QCoreApplication::processEvents();
    require(link.takePendingFrame(&frame), "complete frame delivered");
    require(frame.dmabufId == 1 && frame.surface == 7 && frame.width == 128 && frame.height == 64
            && frame.stride == 640 && frame.format == 0x34324241 && frame.offset == 4096
            && frame.modifier == Q_UINT64_C(0x0102030405060708) && frame.topDown, "wire metadata");
    require(frame.fds.size() == 1, "one fd retained across fragments");
    const int received = frame.fds.first();
    char marker = 0;
    require(fcntl(received, F_GETFD) == FD_CLOEXEC && read(received, &marker, 1) == 1
            && marker == 'X', "correct close-on-exec fd");
    close(received);

    link.sendDmabufResult(frame.dmabufId, Protocol::DmabufImported);
    char result[10]{};
    require(recv(peer, result, sizeof(result), MSG_WAITALL) == 10 && uchar(result[4]) == Protocol::TagDmabufResult
            && result[5] == 1 && result[9] == Protocol::DmabufImported, "DMA-BUF result");
    close(peer);
    return 0;
}
