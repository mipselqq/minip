#include "Desktop.h"
#include "Backend.h"
#include "StatusIcon.h"

#include <QActionGroup>
#include <QApplication>
#include <QEvent>
#include <QMenu>

Desktop::Desktop(Backend &backend, QObject *parent)
    : QObject(parent), m_backend(backend), m_menu(new QMenu),
      m_trayAvailable(QSystemTrayIcon::isSystemTrayAvailable())
{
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
        const auto rules = state.value("rules").toList();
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
    QVariantList list {
        QVariantMap{{"id", "direct_all"}, {"name", tr("Direct All")}},
        QVariantMap{{"id", "proxy_all"}, {"name", tr("Proxy All")}}
    };
    list.append(m_rules);
    return list;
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

void Desktop::notify(const QString &title, const QString &message)
{
    if (m_trayAvailable)
        m_tray.showMessage(title, message);
}

bool Desktop::eventFilter(QObject *watched, QEvent *event)
{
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
    m_disconnectAction->setEnabled(connection.value("intent").toMap().value("requested").toBool()
                                   || !active.isEmpty());
    m_policyMenu->setEnabled(m_backend.ready());
}
