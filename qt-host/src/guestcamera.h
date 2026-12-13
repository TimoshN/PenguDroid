#pragma once

#include <QImage>
#include <QMutex>
#include <QQuickPaintedItem>
#include <memory>

// Host-side photo viewfinder. StreamCamera is resolved lazily so other
// PenguDroid builds still start on systems without a camera backend.
class GuestCamera : public QQuickPaintedItem
{
    Q_OBJECT
    Q_PROPERTY(bool ready READ ready NOTIFY readyChanged)

public:
    explicit GuestCamera(QQuickItem *parent = nullptr);
    ~GuestCamera() override;
    bool ready() const { return m_ready; }
    void paint(QPainter *painter) override;
    Q_INVOKABLE bool start(bool front);
    Q_INVOKABLE void stop();
    Q_INVOKABLE bool freeze();
    Q_INVOKABLE QString savePhoto();

signals:
    void readyChanged();
    void cameraError();

private slots:
    void publishImage();

private:
    struct Stream;
    void receiveImage(QImage image);
    void releaseStream();
    void setReady(bool ready);

    std::unique_ptr<Stream> m_stream;
    QMutex m_imageMutex;
    QImage m_image;
    bool m_ready = false;
    bool m_updateQueued = false;
    bool m_frozen = false;
};
