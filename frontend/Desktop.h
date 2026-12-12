#pragma once

#include <QHash>
#include <QSystemTrayIcon>
#include <QVariantList>
#include <QWindow>

class Backend;

class Desktop final : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QWindow *focusWindow READ focusWindow NOTIFY focusWindowChanged)
    Q_PROPERTY(bool trayAvailable READ trayAvailable CONSTANT)
    Q_PROPERTY(QString marker READ marker NOTIFY statusChanged)
    Q_PROPERTY(QString healthProfile READ healthProfile NOTIFY statusChanged)
    Q_PROPERTY(QString status READ status NOTIFY statusChanged)
    Q_PROPERTY(QString healthTip READ healthTip NOTIFY statusChanged)
    Q_PROPERTY(QVariantList policies READ policies NOTIFY policiesChanged)
    Q_PROPERTY(QString appliedPolicy READ appliedPolicy NOTIFY appliedPolicyChanged)

public:
    explicit Desktop(Backend &backend, QObject *parent = nullptr);
    ~Desktop() override;

    QWindow *focusWindow() const;
    bool trayAvailable() const { return m_trayAvailable; }
    QString marker() const;
    QString healthProfile() const;
    QString status() const;
    QString healthTip() const;
    QVariantList policies() const;
    QString appliedPolicy() const;

    Q_INVOKABLE QString explain(const QVariantMap &failure) const;
    Q_INVOKABLE void positionDialog(QWindow *dialog) const;
    Q_INVOKABLE void positionPreview(QWindow *popup, int top) const;
    Q_INVOKABLE void notify(const QString &title, const QString &message);

signals:
    void focusWindowChanged();
    void statusChanged();
    void policiesChanged();
    void appliedPolicyChanged();
    void showWindow();
    void closeApplication(bool restart);

private:
    bool eventFilter(QObject *watched, QEvent *event) override;
    void updateTray();

    Backend &m_backend;
    QSystemTrayIcon m_tray;
    class QMenu *m_menu;
    class QAction *m_statusAction;
    class QAction *m_disconnectAction;
    class QMenu *m_policyMenu;
    bool m_trayAvailable;
    QVariantList m_rules;
    QHash<QString, QString> m_profileNames;
    QString m_appliedOverride;
    QString m_applied;
    QString m_marker;
    bool m_iconValid = false;
};
