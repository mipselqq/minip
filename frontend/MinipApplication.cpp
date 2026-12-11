#include "MinipApplication.h"

#include <QAbstractButton>
#include <QAction>
#include <QKeyEvent>
#include <QMenu>
#include <QMouseEvent>
#include <QPointer>
#include <QQmlProperty>
#include <QQuickItem>
#include <QQuickWindow>

static bool activatesOnPress(QObject *target, const QPoint &position)
{
    if (auto *menu = qobject_cast<QMenu *>(target)) {
        const auto *action = menu->actionAt(position);
        return action && action->isEnabled() && !action->isSeparator() && !action->menu();
    }
    if (auto *button = qobject_cast<QAbstractButton *>(target))
        return button->isEnabled() && !button->autoRepeat();
    auto *item = qobject_cast<QQuickItem *>(target);
    return item && item->isEnabled() && (item->inherits("QQuickComboBox")
        || (item->inherits("QQuickAbstractButton") && !item->property("autoRepeat").toBool()
            && !item->inherits("QQuickSwitch") && !item->inherits("QQuickSwitchDelegate")));
}

bool MinipApplication::notify(QObject *receiver, QEvent *event)
{
    const auto type = event->type();
    if (type != QEvent::MouseButtonPress && type != QEvent::MouseButtonRelease)
        return QApplication::notify(receiver, event);

    const auto *mouse = static_cast<QMouseEvent *>(event);
    if (mouse->button() != Qt::LeftButton || mouse->source() == Qt::MouseEventSynthesizedByQt
        || (mouse->deviceType() != QInputDevice::DeviceType::Mouse
            && mouse->deviceType() != QInputDevice::DeviceType::TouchPad))
        return QApplication::notify(receiver, event);

    auto *window = qobject_cast<QQuickWindow *>(receiver);
    if (type == QEvent::MouseButtonRelease) {
        auto *item = window ? window->mouseGrabberItem() : nullptr;
        if (item && item->inherits("QQuickSpinBox"))
            item->ungrabMouse();
        return QApplication::notify(receiver, event);
    }
    if (!window && !receiver->isWidgetType())
        return QApplication::notify(receiver, event);

    const QPointer target(receiver);
    const bool handled = QApplication::notify(receiver, event);
    if (!target)
        return handled;

    auto *item = window ? window->mouseGrabberItem() : nullptr;
    if (item && item->inherits("QQuickSpinBox")) {
        // Take the first step now and leave Qt's hold timer running until release.
        const int key = QQmlProperty::read(item, "up.pressed").toBool() ? Qt::Key_Up
            : QQmlProperty::read(item, "down.pressed").toBool() ? Qt::Key_Down : 0;
        if (key) {
            QKeyEvent step(QEvent::KeyPress, key, Qt::NoModifier);
            QApplication::notify(item, &step);
        }
    } else if (activatesOnPress(window ? item : receiver, mouse->position().toPoint())) {
        // Complete the native click now. The physical release no longer has a grabber.
        QMouseEvent release(QEvent::MouseButtonRelease, mouse->position(), mouse->scenePosition(),
                            mouse->globalPosition(), Qt::LeftButton, mouse->buttons() & ~Qt::LeftButton,
                            mouse->modifiers(), mouse->source(), mouse->pointingDevice());
        release.setTimestamp(mouse->timestamp());
        QApplication::notify(target, &release);
    }
    return handled;
}
