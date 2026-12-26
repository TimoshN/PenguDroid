/*
 * The daemon link implementation: u32 length-prefixed frames over a unix
 * stream socket, descriptors as SCM_RIGHTS ancillary data.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "hostlink.h"

#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <string.h>
#include <errno.h>

#include <QClipboard>
#include <QDateTime>
#include <QGuiApplication>
#include <QDebug>
#include <QSocketNotifier>
#include <QTimer>

namespace {

const quint32 kMaxFrame = 4 * 1024 * 1024;
const quint16 kQtProtocolVersion = 2;
const int kMaxClipboardBytes = 1024 * 1024;
const int kMaxWebUrlBytes = 4096; // pengudroid_proto::MAX_WEB_URL_BYTES

template<typename T>
void append(QByteArray *out, const T &value)
{
    const int size = int(sizeof(T));
    char bytes[sizeof(T)] = { 0 };
    for (int i = 0; i < size; ++i)
        bytes[i] = char((quint64(value) >> (8 * i)) & 0xff);
    out->append(bytes, size);
}

template<typename T>
T take(const char *data)
{
    quint64 value = 0;
    for (size_t i = 0; i < sizeof(T); ++i)
        value |= (quint64(uchar(data[i])) << (8 * i));
    return T(value);
}

/** Floats travel as raw IEEE-754 bits, not numeric conversions. */
template<>
void append(QByteArray *out, const float &value)
{
    quint32 bits = 0;
    memcpy(&bits, &value, sizeof(bits));
    append<quint32>(out, bits);
}

template<>
float take(const char *data)
{
    const quint32 bits = take<quint32>(data);
    float value = 0.0f;
    memcpy(&value, &bits, sizeof(value));
    return value;
}

/** One recvmsg, collecting SCM_RIGHTS descriptors. */
qint64 recvOnce(int fd, char *buffer, int length, QList<int> *fds)
{
    iovec iov;
    iov.iov_base = buffer;
    iov.iov_len = size_t(length);
    alignas(cmsghdr) char control[CMSG_SPACE(64 * sizeof(int))];
    msghdr message;
    memset(&message, 0, sizeof(message));
    message.msg_iov = &iov;
    message.msg_iovlen = 1;
    message.msg_control = control;
    message.msg_controllen = sizeof(control);

    const qint64 n = ::recvmsg(fd, &message, MSG_DONTWAIT | MSG_CMSG_CLOEXEC);
    if (n <= 0)
        return n;
    for (cmsghdr *cmsg = CMSG_FIRSTHDR(&message); cmsg; cmsg = CMSG_NXTHDR(&message, cmsg)) {
        if (cmsg->cmsg_level == SOL_SOCKET && cmsg->cmsg_type == SCM_RIGHTS) {
            const int count = int((cmsg->cmsg_len - CMSG_LEN(0)) / sizeof(int));
            const int *data = reinterpret_cast<const int *>(CMSG_DATA(cmsg));
            for (int i = 0; i < count; ++i)
                fds->append(data[i]);
        }
    }
    if (message.msg_flags & MSG_CTRUNC) {
        errno = EMSGSIZE;
        return -1;
    }
    return n;
}

/** Send the whole buffer; fds travel with the first sendmsg. */
bool sendAllWithFds(int fd, const char *data, int length, const QList<int> &fds)
{
    int offset = 0;
    bool fdsPending = !fds.isEmpty();
    while (offset < length) {
        iovec iov;
        iov.iov_base = const_cast<char *>(data + offset);
        iov.iov_len = size_t(length - offset);
        alignas(cmsghdr) char control[CMSG_SPACE(64 * sizeof(int))];
        msghdr message;
        memset(&message, 0, sizeof(message));
        message.msg_iov = &iov;
        message.msg_iovlen = 1;
        if (fdsPending) {
            message.msg_control = control;
            message.msg_controllen = CMSG_SPACE(fds.size() * int(sizeof(int)));
            cmsghdr *cmsg = CMSG_FIRSTHDR(&message);
            cmsg->cmsg_level = SOL_SOCKET;
            cmsg->cmsg_type = SCM_RIGHTS;
            cmsg->cmsg_len = CMSG_LEN(fds.size() * socklen_t(sizeof(int)));
            memcpy(CMSG_DATA(cmsg), &fds.first(), fds.size() * sizeof(int));
        }
        const qint64 n = ::sendmsg(fd, &message, MSG_NOSIGNAL);
        if (n < 0) {
            if (errno == EINTR)
                continue;
            return false;
        }
        offset += int(n);
        fdsPending = false;
    }
    return true;
}

} // namespace

HostLink::HostLink(QObject *parent)
    : QObject(parent)
    , m_autoPickPath(QString::fromLocal8Bit(qgetenv("PENGUDROID_QT_HOST_PICK")))
{
    connect(this, &HostLink::linkBroken, this, [this] {
        setPowerState(0);
        setStatusBarSurface(0);
    });
}

HostLink::~HostLink()
{
    closeSocket();
    for (int fd : m_pendingFrame.fds)
        ::close(fd);
}

void HostLink::closeSocket()
{
    if (m_notifier)
        m_notifier->setEnabled(false);
    if (m_fd >= 0)
        ::close(m_fd);
    m_fd = -1;
    for (int fd : m_readFds)
        ::close(fd);
    m_readFds.clear();
    m_readBuffer.clear();
}

void HostLink::setPowerState(quint8 flags)
{
    if (m_powerState == flags)
        return;
    m_powerState = flags;
    emit powerStateChanged();
}

void HostLink::setStatusBarSurface(quint32 surface)
{
    const bool wasHidden = guestStatusBarHidden();
    m_statusBarSurface = surface;
    if (wasHidden != guestStatusBarHidden())
        emit guestStatusBarHiddenChanged();
}

bool HostLink::connectToDaemon(const QString &socketPath, int timeoutMs)
{
    const QByteArray path = socketPath.toLocal8Bit();
    sockaddr_un address;
    memset(&address, 0, sizeof(address));
    address.sun_family = AF_UNIX;
    const bool abstract = !path.isEmpty() && path.at(0) == '@';
    const QByteArray name = abstract ? path.mid(1) : path;
    if (name.size() + 1 > int(sizeof(address.sun_path))) {
        m_connectionError = tr("Слишком длинный путь к сокету: %1").arg(socketPath);
        qWarning("HostLink: socket path too long: %s", path.constData());
        return false;
    }
    if (abstract) {
        for (int i = 0; i < name.size(); ++i)
            address.sun_path[i + 1] = name.at(i);
    } else {
        memcpy(address.sun_path, name.constData(), size_t(name.size()));
    }
    const socklen_t length = socklen_t(sizeof(address.sun_family) + 1
                                       + (abstract ? name.size() : name.size() + 1));

    const qint64 deadline = QDateTime::currentMSecsSinceEpoch() + qint64(timeoutMs);
    forever {
        m_fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
        if (m_fd >= 0
            && ::connect(m_fd, reinterpret_cast<sockaddr *>(&address),
                         abstract ? length : socklen_t(sizeof(address))) == 0) {
            break;
        }
        m_connectionError = QString::fromLocal8Bit(strerror(errno));
        if (m_fd >= 0) {
            ::close(m_fd);
            m_fd = -1;
        }
        if (QDateTime::currentMSecsSinceEpoch() >= deadline)
            return false;
        usleep(100 * 1000);
    }

    m_connectionError.clear();
    m_notifier = new QSocketNotifier(m_fd, QSocketNotifier::Read, this);
    connect(m_notifier, &QSocketNotifier::activated,
            this, &HostLink::readReady);
    sendReady();
    return true;
}

void HostLink::readReady()
{
    // Do not read across message boundaries: an SCM_RIGHTS bundle at the
    // start of one frame must never be attached to a preceding frame. Keep
    // the bundle with the partial frame if the body arrives on a later read.
    while (m_fd >= 0) {
        int target = 4;
        if (m_readBuffer.size() >= 4) {
            const quint32 length = take<quint32>(m_readBuffer.constData());
            if (length == 0 || length > kMaxFrame) {
                qWarning("HostLink: invalid frame length %u", length);
                break;
            }
            target += int(length);
            if (m_readBuffer.size() == target) {
                const QByteArray body = m_readBuffer.mid(4);
                m_readBuffer.clear();
                QList<int> fds;
                fds.swap(m_readFds);
                handleBody(body, &fds);
                for (int fd : fds)
                    ::close(fd);
                continue;
            }
        }
        char chunk[64 * 1024];
        const int remaining = qMin(target - m_readBuffer.size(), int(sizeof(chunk)));
        const qint64 n = recvOnce(m_fd, chunk, remaining, &m_readFds);
        if (m_readFds.size() > 64) {
            qWarning("HostLink: too many descriptors for one message");
            break;
        }
        if (n > 0) {
            m_readBuffer.append(chunk, int(n));
            continue;
        }
        if (n < 0 && errno == EINTR)
            continue;
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
            return;
        if (n == 0)
            qWarning("HostLink: daemon closed the link");
        else
            qWarning("HostLink: recvmsg failed: %s", strerror(errno));
        break;
    }
    closeSocket();
    emit linkBroken();
}

void HostLink::handleBody(const QByteArray &body, QList<int> *fds)
{
    if (body.isEmpty())
        return;
    const char *data = body.constData();
    const int size = body.size();
    switch (uchar(data[0])) {
    case Protocol::TagHello:
        if (size == 3)
            emit daemonHello(int(take<quint16>(data + 1)));
        break;
    case Protocol::TagStatus: {
        if (size < 8)
            return;
        const quint32 surface = take<quint32>(data + 1);
        const bool isError = uchar(data[5]) != 0;
        const int length = take<quint16>(data + 6);
        if (size < 8 + length)
            return;
        const QString text = QString::fromUtf8(data + 8, length);
        emit statusReceived(surface, isError, text);
        break;
    }
    case Protocol::TagYv12Frame:
    case Protocol::TagFrame: {
        // 1 + 7*4 + 1 + 8 + 2 = 40 bytes of header before the int words.
        if (size < 40)
            return;
        GuestFrame frame;
        frame.surface = take<quint32>(data + 1);
        frame.width = take<quint32>(data + 5);
        frame.height = take<quint32>(data + 9);
        frame.stride = take<quint32>(data + 13);
        frame.format = take<quint32>(data + 17);
        frame.usage = take<quint32>(data + 21);
        frame.allocId = take<quint32>(data + 25);
        frame.cpu = uchar(data[29]) != 0;
        const int intCount = take<quint16>(data + 38);
        if (size < 40 + intCount * 4)
            return;
        if (uchar(data[0]) == Protocol::TagYv12Frame) {
            const int x = take<qint16>(data + 30);
            const int y = take<qint16>(data + 32);
            const int right = take<qint16>(data + 34);
            const int bottom = take<qint16>(data + 36);
            if (frame.cpu || frame.format != 0x32315659 || !frame.allocId
                    || frame.width > 8192 || frame.height > 8192
                    || frame.stride < frame.width || frame.stride > 16384
                    || frame.stride % 32 || frame.height % 2
                    || x < 0 || y < 0 || right <= x || bottom <= y
                    || right > int(frame.width) || bottom > int(frame.height)
                    || intCount > 48 || fds->size() < 2 || fds->size() > 9)
                return;
            frame.videoCrop = QRect(x, y, right - x, bottom - y);
        }
        for (int i = 0; i < intCount; ++i)
            frame.ints.append(take<qint32>(data + 40 + i * 4));
        frame.fds.swap(*fds);
        publishFrame(frame);
        break;
    }
    case Protocol::TagDmabufFrame: {
        const quint32 id = size >= 5 ? take<quint32>(data + 1) : 0;
        if (!id || size != 38 || fds->size() != 1 || uchar(data[37]) > 1) {
            if (id)
                sendDmabufResult(id, Protocol::DmabufFailed);
            break;
        }
        GuestFrame frame;
        frame.dmabufId = id;
        frame.surface = take<quint32>(data + 5);
        frame.width = take<quint32>(data + 9);
        frame.height = take<quint32>(data + 13);
        frame.stride = take<quint32>(data + 17);
        frame.format = take<quint32>(data + 21);
        frame.offset = take<quint32>(data + 25);
        frame.modifier = take<quint64>(data + 29);
        frame.topDown = uchar(data[37]) != 0;
        frame.fds.swap(*fds);
        publishFrame(frame);
        break;
    }
    case Protocol::TagSurfaceClosed:
        if (size >= 5) {
            const quint32 surface = take<quint32>(data + 1);
            if (surface == m_statusBarSurface)
                setStatusBarSurface(0);
            emit surfaceClosed(surface);
        }
        break;
    case Protocol::TagStatusBar:
        if (size == 6 && fds->isEmpty() && uchar(data[5]) <= 1) {
            const quint32 surface = take<quint32>(data + 1);
            if (surface && data[5])
                setStatusBarSurface(surface);
            else if (surface == m_statusBarSurface)
                setStatusBarSurface(0);
        }
        break;
    case Protocol::TagWindowScene: {
        if (size < 10 || size > 5 + 128 * 5 || (size - 5) % 5)
            break;
        std::vector<WindowComposition::Plane> planes;
        planes.reserve((size - 5) / 5);
        for (int i = 5; i < size; i += 5)
            planes.push_back({take<quint32>(data + i), quint8(data[i + 4])});
        emit windowScene(take<quint32>(data + 1), planes);
        break;
    }
    case Protocol::TagSurfaceOrder:
        if (size == 13 || size == 17)
            emit surfaceOrder(take<quint32>(data + 1), take<qint32>(data + 5),
                              take<quint32>(data + 9), size == 17 ? take<quint32>(data + 13) : 0);
        break;
    case Protocol::TagSurfaceLayout:
        // tag + surface + parent + x + y + width + height = 25 bytes.
        if (size >= 25)
            emit surfaceLayout(take<quint32>(data + 1), take<quint32>(data + 5),
                               take<qint32>(data + 9), take<qint32>(data + 13),
                               take<quint32>(data + 17), take<quint32>(data + 21));
        break;
    case Protocol::TagImeShow:
        if (size >= 5)
            emit imeVisibilityRequested(take<quint32>(data + 1), true);
        break;
    case Protocol::TagImeHide:
        if (size >= 5)
            emit imeVisibilityRequested(take<quint32>(data + 1), false);
        break;
    case Protocol::TagTelecomUpdate:
        emit telecomUpdateReceived(body.mid(1));
        break;
    case Protocol::TagPowerState:
        if (size == 2 && uchar(data[1]) <= 3)
            setPowerState(uchar(data[1]));
        break;
    case Protocol::TagNotification:
        emit notificationReceived(body.mid(1));
        break;
    case Protocol::TagOpenWebUrl: {
        if (size <= 1 || size - 1 > kMaxWebUrlBytes
                || QGuiApplication::applicationState() != Qt::ApplicationActive)
            break;

        const QByteArray bytes = body.mid(1);
        const QString text = QString::fromUtf8(bytes);
        if (text.toUtf8() != bytes || text.contains(QChar(0)))
            break;
        const QUrl url(text, QUrl::StrictMode);
        if (url.isValid() && !url.host().isEmpty()
                && (url.scheme() == QStringLiteral("http") || url.scheme() == QStringLiteral("https")))
            emit openWebUrlRequested(url);
        break;
    }
    case Protocol::TagTextMenuState:
        if (size == 14)
            emit textMenuState(take<quint32>(data + 1), take<quint32>(data + 5),
                               uchar(data[9]) & 0x0f, take<quint32>(data + 10));
        break;
    case Protocol::TagClipboard:
        if (size >= 6) {
            const quint32 request = take<quint32>(data + 1);
            const int operation = uchar(data[5]);
            const QByteArray text = body.mid(6);
            // Wayland clipboard reads can run a nested event loop. Finish
            // decoding this batch of socket frames before entering it.
            QTimer::singleShot(0, this, [this, request, operation, text]() {
                handleClipboard(request, operation, text);
            });
        }
        break;
    case Protocol::TagFilePick: {
        // 1 + 4 + 2 + 2 = 9 bytes before the action bytes.
        if (size < 9)
            break;
        const quint32 surface = take<quint32>(data + 1);
        const int actionLength = take<quint16>(data + 5);
        const int mimeLength = take<quint16>(data + 7);
        if (size < 9 + actionLength + mimeLength)
            break;
        emit filePickRequested(
            surface,
            QString::fromUtf8(data + 9, actionLength),
            QString::fromUtf8(data + 9 + actionLength, mimeLength));
        break;
    }
    default:
        break;
    }
}

void HostLink::handleClipboard(quint32 request, int operation, const QByteArray &text)
{
    QClipboard *clipboard = QGuiApplication::clipboard();
    bool ok = clipboard && QGuiApplication::applicationState() == Qt::ApplicationActive;
    QByteArray result;
    if (ok) {
        switch (operation) {
        case Protocol::ClipboardSet:
            ok = text.size() <= kMaxClipboardBytes;
            if (ok)
                clipboard->setText(QString::fromUtf8(text));
            break;
        case Protocol::ClipboardGet:
            result = clipboard->text().toUtf8();
            ok = result.size() <= kMaxClipboardBytes;
            break;
        case Protocol::ClipboardClear:
            clipboard->clear();
            break;
        default:
            ok = false;
            break;
        }
    }
    QByteArray body(1, char(Protocol::TagClipboardReply));
    append<quint32>(&body, request);
    body.append(char(ok));
    if (ok)
        body.append(result);
    sendFrame(body, QList<int>());
}

void HostLink::publishFrame(const GuestFrame &frame)
{
    if (m_hasPendingFrame) {
        for (int fd : m_pendingFrame.fds)
            ::close(fd);
        if (m_pendingFrame.dmabufId)
            sendDmabufResult(m_pendingFrame.dmabufId, Protocol::DmabufDiscarded);
    }
    m_pendingFrame = frame;
    m_hasPendingFrame = true;
    emit frameReceived();
}

bool HostLink::takePendingFrame(GuestFrame *out)
{
    if (!m_hasPendingFrame)
        return false;
    *out = m_pendingFrame;
    m_pendingFrame = GuestFrame();
    m_hasPendingFrame = false;
    return true;
}

bool HostLink::sendFrame(const QByteArray &body, const QList<int> &fds)
{
    if (m_fd < 0)
        return false;
    QByteArray frame;
    append<quint32>(&frame, quint32(body.size()));
    frame.append(body);
    if (!sendAllWithFds(m_fd, frame.constData(), frame.size(), fds)) {
        qWarning("HostLink: send failed: %s", strerror(errno));
        return false;
    }
    return true;
}

void HostLink::sendTelecomReady(bool ready)
{
    QByteArray body(1, char(Protocol::TagTelecomReady));
    body.append(char(ready));
    sendFrame(body, {});
}

bool HostLink::sendTelecomAction(qint32 pid, quint32 id, quint8 action)
{
    QByteArray body(1, char(Protocol::TagTelecomAction));
    append<qint32>(&body, pid);
    append<quint32>(&body, id);
    body.append(char(action));
    return sendFrame(body, {});
}

void HostLink::sendReady()
{
    QByteArray body;
    body.append(char(Protocol::TagReady));
    append<quint16>(&body, kQtProtocolVersion);
    sendFrame(body, {});
}

void HostLink::sendDmabufResult(quint32 frame, int result)
{
    QByteArray body(1, char(Protocol::TagDmabufResult));
    append<quint32>(&body, frame);
    body.append(char(result));
    sendFrame(body, {});
}

bool HostLink::sendTextMenuAction(quint32 surface, quint32 request, int action)
{
    QByteArray body(1, char(Protocol::TagTextMenuAction));
    append<quint32>(&body, surface);
    append<quint32>(&body, request);
    body.append(char(action));
    return sendFrame(body, QList<int>());
}

void HostLink::sendTouch(quint32 surface, int phase, quint32 slot, float x, float y)
{
    QByteArray body;
    body.append(char(Protocol::TagTouch));
    append<quint32>(&body, surface);
    body.append(char(phase));
    append<quint32>(&body, slot);
    append<float>(&body, x);
    append<float>(&body, y);
    sendFrame(body, QList<int>());
}

void HostLink::sendWheel(quint32 surface, float x, float y, float horizontal, float vertical)
{
    QByteArray body(1, char(Protocol::TagWheel));
    append<quint32>(&body, surface);
    append<float>(&body, x);
    append<float>(&body, y);
    append<float>(&body, horizontal);
    append<float>(&body, vertical);
    sendFrame(body, QList<int>());
}

void HostLink::sendKey(quint32 surface, quint32 keycode, bool pressed)
{
    QByteArray body;
    body.append(char(Protocol::TagKey));
    append<quint32>(&body, surface);
    append<quint32>(&body, keycode);
    body.append(char(pressed ? 1 : 0));
    sendFrame(body, QList<int>());
}

void HostLink::sendText(quint32 surface, int kind, const QString &text)
{
    const QByteArray utf8 = text.toUtf8();
    QByteArray body;
    body.append(char(Protocol::TagText));
    append<quint32>(&body, surface);
    body.append(char(kind));
    append<quint16>(&body, quint16(utf8.size()));
    body.append(utf8);
    sendFrame(body, QList<int>());
}

void HostLink::sendGeometry(quint32 surface, quint32 width, quint32 height)
{
    QByteArray body;
    body.append(char(Protocol::TagGeometry));
    append<quint32>(&body, surface);
    append<quint32>(&body, width);
    append<quint32>(&body, height);
    sendFrame(body, QList<int>());
}

void HostLink::sendImeGeometry(quint32 surface, quint32 covered, quint32 viewport)
{
    QByteArray body(1, char(Protocol::TagImeGeometry));
    append<quint32>(&body, surface);
    append<quint32>(&body, covered);
    append<quint32>(&body, viewport);
    sendFrame(body, QList<int>());
}

void HostLink::sendVsync()
{
    QByteArray body;
    body.append(char(Protocol::TagVsync));
    sendFrame(body, QList<int>());
}

void HostLink::sendCloseRequest(quint32 surface)
{
    QByteArray body;
    body.append(char(Protocol::TagCloseRequest));
    append<quint32>(&body, surface);
    sendFrame(body, QList<int>());
}

void HostLink::sendVisibility(quint32 surface, bool visible, bool active)
{
    QByteArray body;
    body.append(char(Protocol::TagVisibility));
    append<quint32>(&body, surface);
    // Old daemons only read the foreground bit. Never grant input on focus loss.
    body.append(char(active ? 1 : 0));
    if (visible && !active)
        body.append(char(1));
    sendFrame(body, QList<int>());
}

void HostLink::sendFilePicked(quint32 surface, const QString &path)
{
    const QByteArray utf8 = path.toUtf8();
    QByteArray body;
    body.append(char(Protocol::TagFilePicked));
    append<quint32>(&body, surface);
    body.append(char(utf8.isEmpty() ? 1 : 0));
    append<quint16>(&body, quint16(utf8.size()));
    body.append(utf8);
    sendFrame(body, QList<int>());
}

void HostLink::sendKey(quint32 surface, int qtKey, const QString &text)
{
    const QByteArray utf8 = text.toUtf8();
    QByteArray body;
    body.append(char(Protocol::TagText));
    append<quint32>(&body, surface);
    body.append(char(Protocol::TextKey));
    append<quint16>(&body, quint16(utf8.size()));
    body.append(utf8);
    append<qint32>(&body, qint32(qtKey));
    sendFrame(body, QList<int>());
}
