#include "Backend.h"

#include <QApplication>
#include <QClipboard>
#include <QDateTime>
#include <QJsonDocument>
#include <QUrl>
#include <cerrno>
#include <fcntl.h>
#include <unistd.h>

Backend::Backend(QObject *parent) : QObject(parent)
{
    m_snapshotTimer.setSingleShot(true);
    m_snapshotTimer.setInterval(80);
    connect(&m_snapshotTimer, &QTimer::timeout, this, &Backend::requestSnapshot);
    m_deadline.setSingleShot(true);
    connect(&m_deadline, &QTimer::timeout, this, [this] {
        if (!m_stopping)
            loseBackend(tr("The VPN backend did not start."));
        m_process.kill();
    });
    connect(&m_output, &QSocketNotifier::activated, this, &Backend::readOutput);
    connect(&m_process, &QProcess::started, this, &Backend::closeWriter);
    connect(&m_process, &QProcess::readyReadStandardError, this, [this] {
        m_process.readAllStandardError();
    });
    connect(&m_process, &QProcess::finished, this, [this] {
        m_deadline.stop();
        closeWriter();
        readOutput();
        closeOutput();
        loseBackend(tr("The VPN backend exited."));
        if (m_stopping)
            emit stopped(m_restart);
    });
    connect(&m_process, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart) {
            m_deadline.stop();
            closeWriter();
            closeOutput();
            loseBackend(tr("Could not start minip-backend. Check the installation and restart the application."));
            if (m_stopping)
                emit stopped(m_restart);
        }
    });
}

Backend::~Backend()
{
    m_process.disconnect(this);
    closeOutput();
    closeWriter();
    if (m_process.state() != QProcess::NotRunning) {
        m_process.kill();
        m_process.waitForFinished(1000);
    }
}

void Backend::start()
{
    if (!openOutput()) {
        loseBackend(tr("Could not open the VPN backend communication channel."));
        return;
    }
    const QString sibling = QCoreApplication::applicationDirPath() + "/minip-backend";
    const QString program = qEnvironmentVariable("MINIP_BACKEND", sibling);
    m_deadline.start(5000);
    m_process.start(program, {});
}

int Backend::request(const QString &command, const QVariantMap &fields)
{
    if (!m_ready || (m_stopping && command != "quit" && command != "set_ui"))
        return 0;
    const int id = ++m_serial;
    QJsonObject message = QJsonObject::fromVariantMap(fields);
    message.insert("id", id);
    message.insert("command", command);
    m_requests.insert(id, command);
    m_process.write(QJsonDocument(message).toJson(QJsonDocument::Compact) + '\n');
    return id;
}

void Backend::shutdown(bool restart)
{
    if (m_stopping)
        return;
    m_stopping = true;
    m_restart = restart;
    emit stoppingChanged();
    if (m_process.state() == QProcess::NotRunning) {
        emit stopped(restart);
        return;
    }
    request("quit");
    m_process.closeWriteChannel();
    m_deadline.start(3500);
}

void Backend::copy(const QString &text)
{
    QApplication::clipboard()->setText(text);
}

QString Backend::clipboard() const
{
    return QApplication::clipboard()->text();
}

QString Backend::happAgent() const
{
    const QString advertised = m_state.value("happ_user_agent").toString();
    if (!advertised.isEmpty())
        return advertised;
    const auto identity = m_state.value("settings").toMap().value("identity").toMap();
    if (identity.value("preset").toString() == "happ_linux")
        return m_state.value("user_agent").toString();

    // Protocol 1 returns the effective identity, which can be a custom value.
    const int day = QDateTime::currentDateTimeUtc().addSecs(3 * 3600).date().day();
    return day % 2 ? QStringLiteral("Happ/4.8.3/Linux/2611171047514")
                   : QStringLiteral("Happ/4.8.3/Linux/2611171047614");
}

QString Backend::localPath(const QUrl &url) const
{
    return url.toLocalFile();
}

bool Backend::openOutput()
{
    // QProcess reports finished when the child exits. Watch the pipe directly
    // so EOF invalidates the client's verification even if the child lingers.
    int descriptors[2];
    if (::pipe2(descriptors, O_CLOEXEC) != 0)
        return false;
    m_readFd = descriptors[0];
    m_writeFd = descriptors[1];
    if (m_writeFd <= STDERR_FILENO) {
        const int duplicate = ::fcntl(m_writeFd, F_DUPFD_CLOEXEC, STDERR_FILENO + 1);
        closeWriter();
        m_writeFd = duplicate;
    }
    if (m_writeFd < 0 || ::fcntl(m_readFd, F_SETFL, O_NONBLOCK) < 0) {
        closeOutput();
        closeWriter();
        return false;
    }

    m_output.setSocket(m_readFd);
    m_output.setEnabled(true);
    m_process.setStandardOutputFile(QProcess::nullDevice());
    m_process.setChildProcessModifier([writer = m_writeFd] {
        if (::dup2(writer, STDOUT_FILENO) < 0)
            ::_exit(126);
    });
    return true;
}

void Backend::closeOutput()
{
    if (m_readFd < 0)
        return;
    m_output.setEnabled(false);
    ::close(m_readFd);
    m_readFd = -1;
}

void Backend::closeWriter()
{
    if (m_writeFd < 0)
        return;
    ::close(m_writeFd);
    m_writeFd = -1;
}

void Backend::readOutput()
{
    if (m_readFd < 0)
        return;
    char chunk[65536];
    bool closed = false;
    for (int i = 0; i < 16; ++i) {
        const auto count = ::read(m_readFd, chunk, sizeof chunk);
        if (count > 0) {
            m_buffer.append(chunk, count);
        } else if (count == 0) {
            closed = true;
            break;
        } else if (errno != EINTR) {
            closed = errno != EAGAIN && errno != EWOULDBLOCK;
            break;
        }
    }
    parseOutput();
    if (closed) {
        closeOutput();
        m_process.closeWriteChannel();
        loseBackend(tr("The VPN backend closed its output."));
    }
}

void Backend::parseOutput()
{
    qsizetype start = 0;
    while (!m_lost) {
        const qsizetype end = m_buffer.indexOf('\n', m_searchFrom);
        if (end < 0)
            break;
        const auto json = QJsonDocument::fromJson(m_buffer.mid(start, end - start));
        if (!json.isObject()) {
            loseBackend(tr("The VPN backend sent an invalid protocol message."));
            m_process.kill();
            break;
        }
        handle(json.object());
        start = m_searchFrom = end + 1;
    }
    m_buffer.remove(0, start);
    m_searchFrom = m_buffer.size();
}

void Backend::handle(const QJsonObject &message)
{
    const QString name = message.value("event").toString();
    if (!m_ready) {
        if (name != "hello" || message.value("protocol").toInt() != 1) {
            loseBackend(tr("The VPN backend uses an incompatible protocol."));
            m_process.kill();
            return;
        }
        m_deadline.stop();
        m_ready = true;
        m_proxy = message.value("proxy").toString();
        m_capabilities = message.value("capabilities").toObject().toVariantMap();
        requestSnapshot();
        emit readyChanged();
        return;
    }

    if (message.contains("reply")) {
        const int id = message.value("reply").toInt();
        const QString command = m_requests.take(id);
        if (command.isEmpty())
            return;
        const bool ok = message.value("ok").toBool();
        const QVariant data = message.value("data").toVariant();
        if (id == m_snapshot) {
            m_snapshot = 0;
            if (ok) {
                m_state = data.toMap();
                setConnection(m_state.value("connection").toMap());
                emit stateChanged();
            }
            if (m_snapshotDirty && !m_snapshotTimer.isActive())
                m_snapshotTimer.start();
        }
        emit reply(id, command, ok, data, message.value("failure").toObject().toVariantMap());
        return;
    }

    bool refresh = name == "state_changed";
    if (name == "connection") {
        const auto next = message.value("connection").toObject().toVariantMap();
        const auto oldSession = m_connection.value("active").toMap().value("session");
        const auto newSession = next.value("active").toMap().value("session");
        refresh = next.value("network") != m_connection.value("network") || oldSession != newSession;
        setConnection(next);
    } else if (!name.isEmpty() && !refresh) {
        emit eventReceived(name, message.toVariantMap());
    }
    if (refresh) {
        m_snapshotDirty = true;
        if (!m_snapshot && !m_snapshotTimer.isActive())
            m_snapshotTimer.start();
    }
}

void Backend::setConnection(const QVariantMap &connection)
{
    if (m_connection == connection)
        return;
    m_connection = connection;
    emit connectionChanged();
}

void Backend::loseBackend(const QString &message)
{
    if (m_lost)
        return;
    m_lost = true;
    m_ready = false;
    m_proxy.clear();
    m_capabilities.clear();
    m_requests.clear();
    m_snapshotTimer.stop();
    setConnection({});
    emit readyChanged();
    if (!m_stopping)
        emit unavailable(message);
}

void Backend::requestSnapshot()
{
    m_snapshotDirty = false;
    m_snapshot = request("snapshot");
}

QString Backend::failureText(const QVariantMap &failure)
{
    const QString stage = failure.value("stage").toString();
    const QString cause = failure.value("cause").toString();
    const QString scope = failure.value("scope").toString();
    const QString detail = failure.value("message").toString();
    QString summary;
    if (cause == "missing_core")
        summary = tr("VPN core is missing");
    else if (cause == "authorization_required")
        summary = tr("TUN authorization required");
    else if (stage == "core_startup")
        summary = tr("VPN core failed to start");
    else if (stage == "tun_setup")
        summary = tr("VPN interface could not be configured");
    else if (cause == "process_exited")
        summary = tr("VPN core exited");
    else if (cause == "session_interrupted")
        summary = tr("The VPN session was interrupted");
    else if (cause == "host_network_unavailable")
        summary = tr("Host network unavailable");
    else if (cause == "network_changed")
        summary = tr("The network changed");
    else if (scope == "service")
        summary = tr("Test service failed");
    else if (stage == "get_headers")
        summary = tr("HTTPS GET failed");
    else if (stage == "get_body")
        summary = tr("Could not read the HTTPS response");
    else if (cause == "invalid_response")
        summary = tr("The response did not pass validation");

    return summary.isEmpty() ? detail
         : detail.isEmpty() ? summary
         : tr("%1. %2").arg(summary, detail);
}

QString Backend::statusText(const QVariantMap &connection)
{
    if (connection.isEmpty())
        return tr("Connection health unavailable");
    const auto active = connection.value("active").toMap();
    const auto health = active.value("health").toMap();
    const auto failure = connection.value("failure").toMap();
    const QString phase = connection.value("phase").toString();
    if (!failure.isEmpty() && phase != "active") {
        const QString detail = failureText(failure);
        if (failure.value("cause").toString() == "authorization_required")
            return detail;
        return phase == "recovering" ? tr("Recovering: %1").arg(detail) : detail;
    }
    if (phase == "starting")
        return tr("Starting VPN");
    if (phase == "recovering")
        return tr("Recovering connection");
    if (phase == "waiting_for_network")
        return tr("Waiting for network");
    if (active.isEmpty())
        return tr("Disconnected");
    const QString state = health.value("state").toString();
    if (state == "connected")
        return tr("Connected");
    if (state == "verification_failed") {
        const auto checkFailure = health.value("failure").toMap();
        const QString scope = checkFailure.value("scope").toString();
        if (scope == "client" || scope == "network" || scope == "service") {
            const QString detail = failureText(checkFailure);
            return detail.isEmpty() ? tr("Verification unavailable") : detail;
        }
        return tr("Verification failed");
    }
    return tr("Checking");
}

QString Backend::marker(const QVariantMap &connection)
{
    const auto active = connection.value("active").toMap();
    if (active.isEmpty())
        return {};
    const auto health = active.value("health").toMap();
    const QString state = health.value("state").toString();
    if (state == "verification_failed") {
        const QString scope = health.value("failure").toMap().value("scope").toString();
        if (scope == "client" || scope == "network" || scope == "service")
            return "unavailable";
    }
    return state;
}
