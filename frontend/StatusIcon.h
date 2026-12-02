#pragma once

#include <QIcon>
#include <QQuickImageProvider>

class StatusIcon final : public QQuickImageProvider
{
public:
    StatusIcon() : QQuickImageProvider(QQuickImageProvider::Pixmap) {}
    QPixmap requestPixmap(const QString &name, QSize *size, const QSize &requestedSize) override;

    static QIcon tray(const QString &state);

private:
    static QPixmap draw(const QString &state, int pixels);
};
