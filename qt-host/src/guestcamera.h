#pragma once

#include <QImage>
#include <QMutex>
#include <QQuickItem>
#include <memory>

// Host-side photo viewfinder. StreamCamera is resolved lazily so other
// PenguDroid builds still start on systems without a camera backend.
class GuestCamera : public QQuickItem
{
    Q_OBJECT
    Q_PROPERTY(bool ready READ ready NOTIFY readyChanged)

public:
    explicit GuestCamera(QQuickItem *parent = nullptr);
    ~GuestCamera() override;
    bool ready() const { return m_ready; }
    Q_INVOKABLE bool start(bool front);
    Q_INVOKABLE void stop();
    Q_INVOKABLE bool freeze();
    Q_INVOKABLE QString savePhoto();

signals:
    void readyChanged();
    void cameraError();
    void photoFrozen();

protected:
    QSGNode *updatePaintNode(QSGNode *oldNode, UpdatePaintNodeData *) override;

private slots:
    void requestUpdate();
    void publishReady();
    void finishFreeze();

private:
    struct Stream;
    struct Frame;
    void receiveFrame(std::unique_ptr<Frame> frame);
    void releaseStream();
    void setReady(bool ready);

    std::unique_ptr<Stream> m_stream;
    QMutex m_imageMutex;
    std::unique_ptr<Frame> m_pending;
    QImage m_image;
    unsigned m_generation = 0;
    bool m_ready = false;
    bool m_presented = false;
    bool m_acceptFrames = false;
    bool m_updateQueued = false;
    bool m_freezeRequested = false;
    bool m_frozen = false;
};
