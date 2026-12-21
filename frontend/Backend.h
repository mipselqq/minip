#pragma once

#include "LogModel.h"

#include <QHash>
#include <QJsonObject>
#include <QProcess>
#include <QSocketNotifier>
#include <QTimer>
#include <QVariantMap>

class QLocalSocket;

class Backend final : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool ready READ ready NOTIFY readyChanged)
    Q_PROPERTY(QString error READ error NOTIFY unavailable)
    Q_PROPERTY(bool stopping READ stopping NOTIFY stoppingChanged)
    Q_PROPERTY(bool foreground READ foreground NOTIFY foregroundChanged)
    Q_PROPERTY(QVariantMap state READ state NOTIFY stateChanged)
    Q_PROPERTY(QVariantMap connection READ connection NOTIFY connectionChanged)
    Q_PROPERTY(QString proxy READ proxy NOTIFY connectionChanged)
    Q_PROPERTY(QVariantMap catalog READ catalog NOTIFY readyChanged)
    Q_PROPERTY(QVariantMap capabilities READ capabilities NOTIFY readyChanged)
    Q_PROPERTY(QAbstractItemModel *applicationLog READ applicationLog CONSTANT)
    Q_PROPERTY(QAbstractItemModel *coreLog READ coreLog CONSTANT)
    Q_PROPERTY(qint64 coreMissed READ coreMissed NOTIFY coreLogStatusChanged)
    Q_PROPERTY(qint64 coreDropped READ coreDropped NOTIFY coreLogStatusChanged)
    Q_PROPERTY(QString coreLogProblem READ coreLogProblem NOTIFY coreLogStatusChanged)

public:
    explicit Backend(QObject *parent = nullptr);
    ~Backend() override;

    bool ready() const { return m_ready; }
    QString error() const { return m_error; }
    bool stopping() const { return m_stopping; }
    bool foreground() const { return m_foreground; }
    Q_INVOKABLE void setForeground(bool foreground);
    QVariantMap state() const { return m_state; }
    QVariantMap connection() const { return m_connection; }
    QString proxy() const;
    QVariantMap catalog() const { return m_catalog; }
    QVariantMap capabilities() const { return m_capabilities; }
    QAbstractItemModel *applicationLog() { return &m_applicationLog; }
    QAbstractItemModel *coreLog() { return &m_coreLog; }
    qint64 coreMissed() const { return m_coreMissed; }
    qint64 coreDropped() const { return m_coreDropped; }
    QString coreLogProblem() const { return m_coreLogProblem; }
    Q_INVOKABLE void setCoreLogsEnabled(bool enabled);
    Q_INVOKABLE void setApplicationLogVisible(bool visible) { m_applicationLog.setPresent(visible); }
    Q_INVOKABLE void logNotice(const QString &text) { m_applicationLog.append(text); }

    Q_INVOKABLE QString activityLabel(const QString &command) const;
    Q_INVOKABLE int request(const QString &command, const QVariantMap &fields = {});
    Q_INVOKABLE void shutdown(bool restart);
    Q_INVOKABLE void copy(const QString &text);
    Q_INVOKABLE QString clipboard() const;
    Q_INVOKABLE QString coreName(const QString &id) const { return m_coreNames.value(id, id); }
    Q_INVOKABLE QString localPath(const QUrl &url) const;

    void start();
    static QString statusText(const QVariantMap &connection);
    static QString failureText(const QVariantMap &failure);
    struct ConnectionIndicator {
        QString profile;
        QString marker;
    };
    static ConnectionIndicator connectionIndicator(const QVariantMap &connection);

signals:
    void readyChanged();
    void stoppingChanged();
    void foregroundChanged();
    void routingApplied(const QString &route);
    void stateChanged();
    void connectionChanged();
    void coreLogStatusChanged();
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
    void requestSnapshot(bool initial = false);
    void receiveCoreLogs(const QJsonObject &batch);
    bool logRejections(const QJsonObject &data);

    LogModel m_applicationLog;
    LogModel m_coreLog;
    qint64 m_coreCursor = 0;
    qint64 m_coreMissed = 0;
    qint64 m_coreDropped = 0;
    int m_coreLogRequest = 0;
    QString m_coreLogProblem;
    bool m_coreLogsEnabled = false;
    QProcess m_process;
#ifdef Q_OS_WIN
    QLocalSocket *m_output = nullptr;
    void *m_writer = nullptr;
#else
    QSocketNotifier m_output{QSocketNotifier::Read};
    int m_readFd = -1;
    int m_writeFd = -1;
#endif
    QTimer m_snapshotTimer;
    QTimer m_deadline;
    QByteArray m_buffer;
    qsizetype m_searchFrom = 0;
    QHash<int, QString> m_requests;
    QHash<int, QString> m_requestedRoutes;
    QVariantMap m_state;
    QVariantMap m_connection;
    QVariantMap m_catalog;
    QHash<QString, QString> m_coreNames;
    QVariantMap m_capabilities;
    int m_serial = 0;
    int m_snapshot = 0;
    bool m_snapshotDirty = false;
    bool m_foreground = true;
    bool m_discardSnapshot = false;
    bool m_haveSnapshot = false;
    qsizetype m_maxRequestBytes = 0;
    bool m_ready = false;
    bool m_stopping = false;
    bool m_restart = false;
    QString m_error;
};
