#include "Desktop.h"
#include "Backend.h"
#include "StatusIcon.h"

#include <QActionGroup>
#include <QApplication>
#include <QEvent>
#include <QMenu>
#include <QScreen>

Desktop::Desktop(Backend &backend, QObject *parent)
    : QObject(parent), m_backend(backend), m_menu(new QMenu),
      m_trayAvailable(QSystemTrayIcon::isSystemTrayAvailable())
{
    connect(qApp, &QGuiApplication::focusWindowChanged, this, &Desktop::focusWindowChanged);
    m_statusAction = m_menu->addAction(QString());
    m_statusAction->setEnabled(false);
    m_menu->addAction(tr("Show minip"), this, &Desktop::showWindow);
    m_disconnectAction = m_menu->addAction(tr("Disconnect"), this, [this] {
        m_backend.request("disconnect");
    });
    m_policyMenu = m_menu->addMenu(tr("Routing policy"));
    m_menu->addSeparator();
    m_menu->addAction(tr("Restart Application"), this, [this] { emit closeApplication(true); });
    m_menu->addAction(tr("Exit"), this, [this] { emit closeApplication(false); });
    m_tray.setContextMenu(m_menu);
    connect(&m_tray, &QSystemTrayIcon::activated, this, [this](QSystemTrayIcon::ActivationReason reason) {
        if (reason == QSystemTrayIcon::Trigger || reason == QSystemTrayIcon::DoubleClick)
            emit showWindow();
    });
    connect(&m_backend, &Backend::connectionChanged, this, [this] {
        emit statusChanged();
        updateTray();
    });
    connect(&m_backend, &Backend::stateChanged, this, [this] {
        m_appliedOverride.clear();
        const auto state = m_backend.state();
        const auto profiles = state.value("profiles").toList();
        m_profileNames.clear();
        m_profileNames.reserve(profiles.size());
        for (const auto &row : profiles) {
            const auto profile = row.toMap();
            m_profileNames.insert(profile.value("id").toString(), profile.value("name").toString());
        }
        auto rules = m_backend.catalog().value("routes").toList();
        rules.append(state.value("rules").toList());
        if (m_rules != rules) {
            m_rules = rules;
            emit policiesChanged();
        }
        updateTray();
    });
    connect(&m_backend, &Backend::routingApplied, this, [this](const QString &route) {
        m_appliedOverride = route;
        updateTray();
    });
    connect(&m_backend, &Backend::readyChanged, this, &Desktop::updateTray);
    qApp->installEventFilter(this);
    connect(m_policyMenu, &QMenu::aboutToShow, this, [this] {
        m_policyMenu->clear();
        // This group lasts as long as its actions, including while the menu is open.
        auto *choice = new QActionGroup(m_policyMenu);
        connect(m_policyMenu, &QMenu::aboutToHide, choice, &QObject::deleteLater);
        const auto entries = policies();
        for (const auto &entry : entries) {
            const auto policy = entry.toMap();
            const QString id = policy.value("id").toString();
            const QString label = policy.value("name").toString().replace("&", "&&");
            auto *action = m_policyMenu->addAction(label);
            action->setActionGroup(choice);
            action->setCheckable(true);
            action->setChecked(id == appliedPolicy());
            action->setEnabled(m_backend.ready());
            connect(action, &QAction::triggered, this, [this, id, choice] {
                for (auto *entry : choice->actions())
                    entry->setChecked(entry->data().toString() == appliedPolicy());
                m_backend.request("apply_routing", {{"route", id}});
            });
            action->setData(id);
        }
    });
    updateTray();
    if (m_trayAvailable)
        m_tray.show();
}

Desktop::~Desktop()
{
    m_tray.hide();
    m_tray.setContextMenu(nullptr);
    delete m_menu;
}

QString Desktop::marker() const
{
    return Backend::connectionIndicator(m_backend.connection()).marker;
}

QString Desktop::healthProfile() const
{
    return Backend::connectionIndicator(m_backend.connection()).profile;
}

QString Desktop::status() const
{
    return Backend::statusText(m_backend.connection());
}

QString Desktop::healthTip() const
{
    const auto connection = m_backend.connection();
    const auto active = connection.value("active").toMap();
    if (active.isEmpty())
        return status();
    const auto health = active.value("health").toMap();
    const auto healthFailure = health.value("failure").toMap();
    const auto failure = Backend::failureText(healthFailure);
    auto activeConnection = connection;
    activeConnection.insert("phase", "active");
    QString text = Backend::statusText(activeConnection);
    if (!failure.isEmpty() && failure != text)
        text += '\n' + failure;
    if (active.value("checking").toBool())
        text += '\n' + tr("An HTTPS check is running.");
    else if (!active.value("check_in_ms").isNull())
        text += '\n' + tr("The next HTTPS check is scheduled.");
    return text;
}

QVariantList Desktop::policies() const
{
    return m_rules;
}

QString Desktop::appliedPolicy() const
{
    const auto active = m_backend.connection().value("active").toMap();
    if (!active.isEmpty())
        return active.value("routing").toString();
    return m_appliedOverride.isEmpty() ? m_backend.state().value("routing").toString() : m_appliedOverride;
}

QString Desktop::explain(const QVariantMap &failure) const
{
    return Backend::failureText(failure);
}

QWindow *Desktop::focusWindow() const
{
    return QGuiApplication::focusWindow();
}

void Desktop::positionDialog(QWindow *dialog) const
{
    auto *parent = dialog->transientParent();
    auto *screen = parent->screen();
    dialog->setScreen(screen);
    const auto area = screen->availableGeometry().adjusted(16, 40, -16, -24);
    dialog->resize(dialog->size().boundedTo(area.size()).expandedTo(dialog->minimumSize()));

    // Wayland places transient windows through the compositor.
    if (QGuiApplication::platformName().startsWith("wayland"))
        return;
    QRect bounds(QPoint(), dialog->size());
    bounds.moveCenter(parent->geometry().center());
    dialog->setPosition(qBound(area.left(), bounds.left(), qMax(area.left(), area.right() - bounds.width() + 1)),
                        qBound(area.top(), bounds.top(), qMax(area.top(), area.bottom() - bounds.height() + 1)));
}

void Desktop::positionPreview(QWindow *popup, int top) const
{
    auto *editor = popup->transientParent();
    popup->setScreen(editor->screen());
    const auto area = editor->screen()->availableGeometry();
    const int width = qMin(440, area.width() / 2 - 12);
    QPoint position(editor->x() - width, top);
    // Keep the text fields aligned by shortening the popup on small screens.
    // On Wayland only the space within the parent is known to be available.
    const bool wayland = QGuiApplication::platformName().startsWith("wayland");
    const auto bounds = wayland ? editor->geometry() : area;
    const int height = qBound(120, bounds.bottom() - top + 1, 630);
    if (!wayland) {
        position.setX(qBound(area.left(), position.x(), area.right() - width + 1));
        position.setY(qBound(area.top(), position.y(), area.bottom() - height + 1));
    }
    popup->setGeometry(QRect(position, QSize(width, height)));
}

void Desktop::notify(const QString &title, const QString &message)
{
    if (m_trayAvailable)
        m_tray.showMessage(title, message);
}

bool Desktop::eventFilter(QObject *watched, QEvent *event)
{
#ifdef Q_OS_MACOS
    if (watched == qApp && event->type() == QEvent::Quit && !m_backend.stopping()) {
        event->ignore();
        emit closeApplication(false);
        return true;
    }
#endif
    if (watched == qApp && (event->type() == QEvent::ApplicationPaletteChange || event->type() == QEvent::ThemeChange)) {
        m_iconValid = false;
        updateTray();
    }
    return QObject::eventFilter(watched, event);
}

void Desktop::updateTray()
{
    const QString applied = appliedPolicy();
    if (applied != m_applied) {
        m_applied = applied;
        emit appliedPolicyChanged();
    }
    const auto connection = m_backend.connection();
    const auto active = connection.value("active").toMap();
    const auto indicator = Backend::connectionIndicator(connection);
    const QString name = m_profileNames.value(indicator.profile);
    QString text = active.isEmpty() ? status() : healthTip();
    const QString phase = connection.value("phase").toString();
    if (!active.isEmpty() && phase == "starting")
        text += '\n' + status();
    const auto failure = connection.value("failure").toMap();
    if (phase == "active" && !failure.isEmpty())
        text += '\n' + Backend::failureText(failure);
    const QString title = name.isEmpty() ? tr("minip") : name;
    m_tray.setToolTip(title + '\n' + text);
    const QString &current = indicator.marker;
    if (!m_iconValid || current != m_marker) {
        m_iconValid = true;
        m_marker = current;
        m_tray.setIcon(StatusIcon::tray(current));
    }
    QString menuStatus = phase == "active" && !failure.isEmpty()
        ? Backend::failureText(failure) : status();
    m_statusAction->setText(menuStatus.replace("&", "&&"));
    m_disconnectAction->setEnabled(connection.value("can_disconnect").toBool());
    m_policyMenu->setEnabled(m_backend.ready());
}
