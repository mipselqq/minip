#pragma once

#include <QSystemTrayIcon>
#include <QVariantList>

class Backend;

class Desktop final : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool trayAvailable READ trayAvailable CONSTANT)
    Q_PROPERTY(QString marker READ marker NOTIFY statusChanged)
    Q_PROPERTY(QString status READ status NOTIFY statusChanged)
    Q_PROPERTY(QString healthTip READ healthTip NOTIFY statusChanged)
    Q_PROPERTY(QVariantList policies READ policies NOTIFY policiesChanged)
    Q_PROPERTY(QString appliedPolicy READ appliedPolicy NOTIFY policiesChanged)

public:
    explicit Desktop(Backend &backend, QObject *parent = nullptr);
    ~Desktop() override;

    bool trayAvailable() const { return m_trayAvailable; }
    QString marker() const;
    QString status() const;
    QString healthTip() const;
    QVariantList policies() const;
    QString appliedPolicy() const;

    Q_INVOKABLE QString explain(const QVariantMap &failure) const;
    Q_INVOKABLE void notify(const QString &title, const QString &message);

signals:
    void statusChanged();
    void policiesChanged();
    void showWindow();
    void closeApplication(bool restart);

private:
    void updateTray();

    Backend &m_backend;
    QSystemTrayIcon m_tray;
    class QMenu *m_menu;
    class QAction *m_statusAction;
    class QAction *m_disconnectAction;
    class QMenu *m_policyMenu;
    bool m_trayAvailable;
};
