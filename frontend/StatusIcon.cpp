#include "StatusIcon.h"

#include <QPainter>

QPixmap StatusIcon::draw(const QString &state, int pixels)
{
    QPixmap image(pixels, pixels);
    image.fill(Qt::transparent);
    QPainter painter(&image);
    painter.setRenderHint(QPainter::Antialiasing);
    painter.scale(pixels / 16.0, pixels / 16.0);
    QColor backing = "#f3f5f7";
    if (state == "connected")
        backing = "#4fdb82";
    else if (state == "verification_failed")
        backing = "#ff777b";
    else if (state == "checking")
        backing = "#ffdb68";
    else if (state == "unavailable")
        backing = "#c5bafa";

    painter.setPen(QPen(QColor("#181a20"), 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    painter.setBrush(backing);
    painter.drawEllipse(QRectF(1, 1, 14, 14));
    painter.setBrush(Qt::NoBrush);
    if (state == "connected") {
        painter.drawPolyline(QPolygonF{{4.5, 8}, {7, 10.5}, {11.6, 5.7}});
    } else if (state == "verification_failed") {
        painter.drawLine(QPointF(5.5, 5.5), QPointF(10.5, 10.5));
        painter.drawLine(QPointF(5.5, 10.5), QPointF(10.5, 5.5));
    } else if (state == "unavailable") {
        painter.drawLine(QPointF(8, 4.5), QPointF(8, 8.5));
        painter.drawPoint(QPointF(8, 11));
    } else if (state == "checking") {
        painter.drawPolyline(QPolygonF{{8, 4}, {8, 8}, {11, 9.5}});
    } else {
        painter.drawRoundedRect(QRectF(4.5, 7, 7, 4.5), 1, 1);
        painter.drawArc(QRectF(6, 4, 4, 6), 0, 180 * 16);
    }
    return image;
}

QPixmap StatusIcon::requestPixmap(const QString &name, QSize *size, const QSize &requested)
{
    const int pixels = requested.isValid() ? qMin(requested.width(), requested.height()) : 16;
#ifdef Q_OS_WIN
    static const QHash<QString, ushort> glyphs {
        {"list-add", 0xe710}, {"view-list-tree", 0xe8b7}, {"view-list-details", 0xe8fd},
        {"network-disconnect", 0xe71a}, {"network-connect", 0xe768}, {"dialog-warning", 0xe7ba},
        {"network-workgroup", 0xe9d9}, {"view-refresh", 0xe72c}, {"view-filter", 0xe71c},
        {"edit-clear", 0xe894}, {"network-vpn", 0xe705}, {"settings-configure", 0xe713},
        {"application-menu", 0xe700}, {"window-close", 0xe711}, {"edit-copy", 0xe8c8}
    };
    if (const auto glyph = glyphs.value(name)) {
        QPixmap icon(pixels, pixels);
        icon.fill(Qt::transparent);
        QPainter painter(&icon);
        QFont font({"Segoe Fluent Icons", "Segoe MDL2 Assets"});
        font.setPixelSize(pixels);
        painter.setFont(font);
        painter.drawText(icon.rect(), Qt::AlignCenter, QString(QChar(glyph)));
        if (size)
            *size = icon.size();
        return icon;
    }
#endif
    const auto pixmap = draw(name, pixels);
    if (size)
        *size = pixmap.size();
    return pixmap;
}

QIcon StatusIcon::tray(const QString &state)
{
    if (state.isEmpty()) {
        const auto themed = QIcon::fromTheme("minip", QIcon::fromTheme("network-vpn"));
        if (!themed.isNull())
            return themed;
    }
    QIcon icon;
    for (int pixels : {16, 22, 24, 32, 48, 64})
        icon.addPixmap(draw(state, pixels));
    return icon;
}
