#include "Desktop.h"
#include "Backend.h"
#include "StatusIcon.h"

#include <QActionGroup>
#include <QApplication>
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
        emit policiesChanged();
        updateTray();
    });
    connect(&m_backend, &Backend::stateChanged, this, [this] {
        emit policiesChanged();
        updateTray();
    });
    connect(&m_backend, &Backend::readyChanged, this, &Desktop::updateTray);
    connect(qApp, &QGuiApplication::paletteChanged, this, &Desktop::updateTray);
    connect(m_policyMenu, &QMenu::aboutToShow, this, [this] {
        m_policyMenu->clear();
        // This group lasts as long as its actions, including while the menu is open.
        auto *choice = new QActionGroup(m_policyMenu);
        connect(m_policyMenu, &QMenu::aboutToHide, choice, &QObject::deleteLater);
        const auto entries = policies();
        for (const auto &entry : entries) {
            const auto policy = entry.toMap();
            const QString id = policy.value("id").toString();
            auto *action = m_policyMenu->addAction(policy.value("name").toString());
            action->setActionGroup(choice);
            action->setCheckable(true);
            action->setChecked(id == appliedPolicy());
            action->setEnabled(m_backend.ready());
            connect(action, &QAction::triggered, this, [this, id] {
                m_backend.request("apply_routing", {{"route", id}});
            });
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
    return Backend::marker(m_backend.connection());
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
    list.append(m_backend.state().value("rules").toList());
    return list;
}

QString Desktop::appliedPolicy() const
{
    const auto active = m_backend.connection().value("active").toMap();
    if (!active.isEmpty())
        return active.value("routing").toString();
    return m_backend.state().value("routing").toString();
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

void Desktop::updateTray()
{
    const auto connection = m_backend.connection();
    const auto active = connection.value("active").toMap();
    QString name;
    const auto rows = m_backend.state().value("profiles").toList();
    for (const auto &row : rows) {
        if (active.isEmpty())
            break;
        const auto profile = row.toMap();
        if (profile.value("id") == active.value("profile")) {
            name = profile.value("name").toString();
            break;
        }
    }
    const QString text = active.isEmpty() ? status() : healthTip();
    const QString title = name.isEmpty() ? tr("minip") : name;
    m_tray.setToolTip(title + '\n' + text);
    m_tray.setIcon(StatusIcon::tray(marker()));
    m_statusAction->setText(text.section('\n', 0, 0));
    m_disconnectAction->setEnabled(connection.value("intent").toMap().value("requested").toBool()
                                   || !active.isEmpty());
    m_policyMenu->setEnabled(m_backend.ready());
}
