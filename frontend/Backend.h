#pragma once

#include <QHash>
#include <QJsonObject>
#include <QProcess>
#include <QSocketNotifier>
#include <QTimer>
#include <QVariantMap>

class Backend final : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool ready READ ready NOTIFY readyChanged)
    Q_PROPERTY(bool stopping READ stopping NOTIFY stoppingChanged)
    Q_PROPERTY(QVariantMap state READ state NOTIFY stateChanged)
    Q_PROPERTY(QVariantMap connection READ connection NOTIFY connectionChanged)
    Q_PROPERTY(QString proxy READ proxy NOTIFY readyChanged)
    Q_PROPERTY(QVariantMap capabilities READ capabilities NOTIFY readyChanged)

public:
    explicit Backend(QObject *parent = nullptr);
    ~Backend() override;

    bool ready() const { return m_ready; }
    bool stopping() const { return m_stopping; }
    QVariantMap state() const { return m_state; }
    QVariantMap connection() const { return m_connection; }
    QString proxy() const { return m_proxy; }
    QVariantMap capabilities() const { return m_capabilities; }

    Q_INVOKABLE int request(const QString &command, const QVariantMap &fields = {});
    Q_INVOKABLE void shutdown(bool restart);
    Q_INVOKABLE void copy(const QString &text);
    Q_INVOKABLE QString clipboard() const;
    Q_INVOKABLE QString happAgent() const;
    Q_INVOKABLE QString localPath(const QUrl &url) const;

    void start();
    static QString statusText(const QVariantMap &connection);
    static QString failureText(const QVariantMap &failure);
    static QString marker(const QVariantMap &connection);

signals:
    void readyChanged();
    void stoppingChanged();
    void stateChanged();
    void connectionChanged();
    void reply(int id, const QString &command, bool ok, const QVariant &data,
               const QVariantMap &failure);
    void eventReceived(const QString &name, const QVariantMap &event);
    void unavailable(const QString &message);
    void stopped(bool restart);

private:
    bool openOutput();
    void closeOutput();
    void closeWriter();
    void readOutput();
    void parseOutput();
    void handle(const QJsonObject &message);
    void setConnection(const QVariantMap &connection);
    void loseBackend(const QString &message);
    void requestSnapshot();

    QProcess m_process;
    QSocketNotifier m_output{QSocketNotifier::Read};
    int m_readFd = -1;
    int m_writeFd = -1;
    QTimer m_snapshotTimer;
    QTimer m_deadline;
    QByteArray m_buffer;
    qsizetype m_searchFrom = 0;
    QHash<int, QString> m_requests;
    QVariantMap m_state;
    QVariantMap m_connection;
    QString m_proxy;
    QVariantMap m_capabilities;
    int m_serial = 0;
    int m_snapshot = 0;
    bool m_snapshotDirty = false;
    bool m_ready = false;
    bool m_stopping = false;
    bool m_restart = false;
    bool m_lost = false;
};
