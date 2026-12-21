#include "Backend.h"

#include <QApplication>
#include <QClipboard>
#include <QJsonArray>
#include <QJsonDocument>
#include <QMap>
#include <QStringList>
#include <QUrl>
#ifdef Q_OS_WIN
#include <QLocalServer>
#include <QLocalSocket>
#include <QUuid>
#include <qt_windows.h>
#else
#include <cerrno>
#include <fcntl.h>
#include <unistd.h>
#endif
#include <utility>

QString Backend::activityLabel(const QString &command) const
{
    static const QHash<QString, const char *> labels {
        {"connect", QT_TRANSLATE_NOOP("Backend", "Connect")},
        {"set_modes", QT_TRANSLATE_NOOP("Backend", "Change connection modes")},
        {"authorize_tun", QT_TRANSLATE_NOOP("Backend", "Authorize TUN")},
        {"disconnect", QT_TRANSLATE_NOOP("Backend", "Disconnect")},
        {"verify", QT_TRANSLATE_NOOP("Backend", "Verify connection")},
        {"create_group", QT_TRANSLATE_NOOP("Backend", "Create group")},
        {"reorder_groups", QT_TRANSLATE_NOOP("Backend", "Reorder groups")},
        {"paste", QT_TRANSLATE_NOOP("Backend", "Import profiles and subscriptions")},
        {"add_subscription", QT_TRANSLATE_NOOP("Backend", "Add subscription")},
        {"remove_source", QT_TRANSLATE_NOOP("Backend", "Remove subscription")},
        {"remove_sources", QT_TRANSLATE_NOOP("Backend", "Remove subscriptions")},
        {"refresh", QT_TRANSLATE_NOOP("Backend", "Refresh subscription")},
        {"apply_routing", QT_TRANSLATE_NOOP("Backend", "Apply routing policy")},
        {"save_routing", QT_TRANSLATE_NOOP("Backend", "Save routing policy")},
        {"remove_routing", QT_TRANSLATE_NOOP("Backend", "Delete routing profile")},
        {"refresh_rulesets", QT_TRANSLATE_NOOP("Backend", "Refresh routing rulesets")},
        {"apply_settings", QT_TRANSLATE_NOOP("Backend", "Apply settings")},
        {"speedtest", QT_TRANSLATE_NOOP("Backend", "Speedtest")},
        {"clear_stats", QT_TRANSLATE_NOOP("Backend", "Clear Stats")},
        {"export", QT_TRANSLATE_NOOP("Backend", "Export application state")},
        {"preview_import", QT_TRANSLATE_NOOP("Backend", "Read application archive")},
        {"import", QT_TRANSLATE_NOOP("Backend", "Replace application state")},
        {"cancel", QT_TRANSLATE_NOOP("Backend", "Cancel operation")}
    };
    const char *label = labels.value(command == "import_text" ? "paste" : command, nullptr);
    return label ? QCoreApplication::translate("Backend", label) : QString();
}

namespace {
QString operationPhase(const QString &phase)
{
    static const QHash<QString, const char *> phases {
        {"authorizing_tun", QT_TRANSLATE_NOOP("Backend", "Requesting TUN authorization")},
        {"setting_up_tun", QT_TRANSLATE_NOOP("Backend", "Setting up TUN")},
        {"verifying", QT_TRANSLATE_NOOP("Backend", "Checking connectivity")},
        {"completed", QT_TRANSLATE_NOOP("Backend", "Completed")},
        {"failed", QT_TRANSLATE_NOOP("Backend", "Failed")},
        {"cancelled", QT_TRANSLATE_NOOP("Backend", "Cancelled")}
    };
    const char *label = phases.value(phase, nullptr);
    return label ? QCoreApplication::translate("Backend", label) : QString();
}
}

Backend::Backend(QObject *parent) : QObject(parent)
{
    m_snapshotTimer.setSingleShot(true);
    m_snapshotTimer.setInterval(80);
    connect(&m_snapshotTimer, &QTimer::timeout, this, [this] { requestSnapshot(); });
    m_deadline.setSingleShot(true);
    connect(&m_deadline, &QTimer::timeout, this, [this] {
        if (!m_stopping)
            loseBackend(tr("The VPN backend did not start."));
        m_process.kill();
    });
#ifndef Q_OS_WIN
    connect(&m_output, &QSocketNotifier::activated, this, &Backend::readOutput);
#endif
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
    m_coreCursor = m_coreMissed = m_coreDropped = 0;
    m_coreLogRequest = 0;
    m_coreLogsEnabled = false;
    m_coreLogProblem.clear();
    m_coreLog.clear();
    emit coreLogStatusChanged();
    if (!openOutput()) {
        loseBackend(tr("Could not open the VPN backend communication channel."));
        return;
    }
    QString sibling = QCoreApplication::applicationDirPath() + "/minip-backend";
#ifdef Q_OS_WIN
    sibling += ".exe";
#endif
    const QString program = qEnvironmentVariable("MINIP_BACKEND", sibling);
    m_deadline.start(5000);
#ifdef Q_OS_WIN
    if (program.endsWith(".py")) {
        m_process.start("python", {"-u", program});
        return;
    }
#endif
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
    if (command == "apply_routing")
        m_requestedRoutes.insert(id, fields.value("route").toString());
    const auto line = QJsonDocument(message).toJson(QJsonDocument::Compact) + '\n';
    if (line.size() <= m_maxRequestBytes) {
        m_process.write(line);
    } else {
        // Callers record the request id before receiving a reply.
        QTimer::singleShot(0, this, [this, id] {
            if (!m_requests.contains(id))
                return;
            const QJsonObject failure{{"scope", "operation"}, {"stage", "validation"},
                                      {"cause", "invalid_input"}, {"message", tr("Request exceeds the size limit.")}};
            handle({{"reply", id}, {"ok", false}, {"failure", failure}});
        });
    }
    return id;
}

void Backend::setForeground(bool foreground)
{
    if (foreground == m_foreground)
        return;

    m_foreground = foreground;
    if (!foreground) {
        m_snapshotTimer.stop();
        m_snapshotDirty = true;
        if (m_snapshot && m_haveSnapshot)
            m_discardSnapshot = true;
    }
    emit foregroundChanged();
    if (foreground && m_ready && !m_snapshot)
        requestSnapshot();
}

void Backend::setCoreLogsEnabled(bool enabled)
{
    m_coreLog.setPresent(enabled);
    if (enabled == m_coreLogsEnabled)
        return;

    m_coreLogsEnabled = enabled && m_ready && m_capabilities.value("core_logs").toBool();
    m_coreLogProblem.clear();
    emit coreLogStatusChanged();
    if (!m_ready || !m_capabilities.value("core_logs").toBool())
        return;

    QVariantMap fields{{"enabled", m_coreLogsEnabled}};
    if (m_coreLogsEnabled)
        fields.insert("after", m_coreCursor);
    m_coreLogRequest = request("subscribe_core_logs", fields);
}

void Backend::receiveCoreLogs(const QJsonObject &batch)
{
    if (!m_coreLogsEnabled)
        return;

    const qint64 previousCursor = m_coreCursor;
    QList<QVariantMap> entries;
    const auto incoming = batch.value("entries").toArray();
    entries.reserve(incoming.size());
    for (const auto &value : incoming) {
        const auto row = value.toObject();
        const qint64 sequence = row.value("sequence").toInteger();
        if (sequence <= m_coreCursor)
            continue;
        m_coreCursor = sequence;
        entries.append(row.toVariantMap());
    }
    const auto cursor = batch.value("cursor").toInteger();
    m_coreCursor = qMax(m_coreCursor, cursor);
    const qint64 missed = m_coreCursor > previousCursor ? qMax<qint64>(0, batch.value("missed").toInteger()) : 0;
    const qint64 dropped = batch.value("dropped_total").toInteger();
    if (missed || dropped > m_coreDropped) {
        m_coreLog.noteGap();
        m_coreMissed += missed;
        m_coreDropped = qMax(m_coreDropped, dropped);
        emit coreLogStatusChanged();
    }
    m_coreLog.appendBatch(std::move(entries));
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

QString Backend::localPath(const QUrl &url) const
{
    return url.toLocalFile();
}

#ifdef Q_OS_WIN
bool Backend::openOutput()
{
    QLocalServer server;
    server.setSocketOptions(QLocalServer::UserAccessOption);
    if (!server.listen("minip-output-" + QUuid::createUuid().toString(QUuid::Id128)))
        return false;
    SECURITY_ATTRIBUTES security{sizeof(SECURITY_ATTRIBUTES), nullptr, TRUE};
    HANDLE writer = CreateFileW(server.fullServerName().toStdWString().c_str(), GENERIC_WRITE,
                                0, &security, OPEN_EXISTING, 0, nullptr);
    if (writer == INVALID_HANDLE_VALUE)
        return false;
    if (!server.waitForNewConnection(1000) || !(m_output = server.nextPendingConnection())) {
        CloseHandle(writer);
        return false;
    }
    m_output->setParent(this);
    connect(m_output, &QLocalSocket::readyRead, this, &Backend::readOutput);
    connect(m_output, &QLocalSocket::disconnected, this, [this] {
        readOutput();
        closeOutput();
        m_process.closeWriteChannel();
        loseBackend(tr("The VPN backend closed its output."));
    });
    m_writer = writer;
    m_process.setStandardOutputFile(QProcess::nullDevice());
    m_process.setCreateProcessArgumentsModifier([writer](QProcess::CreateProcessArguments *args) {
        args->startupInfo->hStdOutput = writer;
        args->flags |= CREATE_NO_WINDOW;
    });
    return true;
}

void Backend::closeOutput()
{
    if (!m_output)
        return;
    m_output->disconnect(this);
    m_output->deleteLater();
    m_output = nullptr;
}

void Backend::closeWriter()
{
    if (m_writer)
        CloseHandle(std::exchange(m_writer, nullptr));
}

void Backend::readOutput()
{
    if (!m_output)
        return;
    m_buffer.append(m_output->readAll());
    parseOutput();
}
#else
bool Backend::openOutput()
{
    // QProcess reports finished when the child exits. Watch the pipe directly
    // so EOF invalidates the client's verification even if the child lingers.
    int descriptors[2];
#ifdef Q_OS_MACOS
    if (::pipe(descriptors) != 0)
        return false;
    if (::fcntl(descriptors[0], F_SETFD, FD_CLOEXEC) < 0
        || ::fcntl(descriptors[1], F_SETFD, FD_CLOEXEC) < 0) {
        ::close(descriptors[0]);
        ::close(descriptors[1]);
        return false;
    }
#else
    if (::pipe2(descriptors, O_CLOEXEC) != 0)
        return false;
#endif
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

#endif

void Backend::parseOutput()
{
    qsizetype start = 0;
    while (m_error.isEmpty()) {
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
        m_maxRequestBytes = message.value("max_request_bytes").toInteger();
        const auto catalog = message.value("catalog").toObject();
        if (name != "hello" || message.value("protocol").toInt() != 1 || m_maxRequestBytes <= 0
            || catalog.value("cores").toArray().isEmpty() || catalog.value("routes").toArray().isEmpty()
            || !catalog.value("new_route_text").isString() || !catalog.value("routing_help").isString()) {
            loseBackend(tr("The VPN backend is incompatible. Install matching versions of minip and its backend."));
            m_process.kill();
            return;
        }
        m_deadline.stop();
        m_ready = true;
        m_catalog = catalog.toVariantMap();
        const auto cores = m_catalog.value("cores").toList();
        for (const auto &item : cores) {
            const auto core = item.toMap();
            m_coreNames.insert(core.value("value").toString(), core.value("name").toString());
        }
        const auto capabilities = message.value("capabilities");
        m_capabilities = capabilities.toObject().toVariantMap();
        for (const auto &capability : capabilities.toArray()) {
            const QString name = capability.toString();
            if (!name.isEmpty())
                m_capabilities.insert(name, true);
        }
        m_applicationLog.append(tr("VPN backend ready"));
        requestSnapshot(true);
        emit readyChanged();
        return;
    }

    if (message.contains("reply")) {
        const int id = message.value("reply").toInt();
        const QString command = m_requests.take(id);
        if (command.isEmpty())
            return;
        const bool ok = message.value("ok").toBool();
        if (command == "subscribe_core_logs") {
            if (id == m_coreLogRequest && !ok && m_coreLogsEnabled) {
                m_coreLogsEnabled = false;
                m_coreLogProblem = failureText(message.value("failure").toObject().toVariantMap());
                if (m_coreLogProblem.isEmpty())
                    m_coreLogProblem = tr("Could not subscribe to core logs.");
                emit coreLogStatusChanged();
            }
            emit reply(id, command, ok, {}, {});
            return;
        }
        const QVariant data = message.value("data").toVariant();
        if (id == m_snapshot) {
            m_snapshot = 0;
            const bool discarded = std::exchange(m_discardSnapshot, false);
            if (ok && !discarded) {
                m_haveSnapshot = true;
                m_state = data.toMap();
                setConnection(m_state.value("connection").toMap());
                emit stateChanged();
            }
            if (m_foreground && m_snapshotDirty && !m_snapshotTimer.isActive())
                m_snapshotTimer.start();
            if (discarded)
                return;
        }
        if (ok && command == "set_ui" && data.toMap().contains("ui"))
            m_state.insert("ui", data.toMap().value("ui"));
        if (command == "apply_routing") {
            const QString route = m_requestedRoutes.take(id);
            if (ok && !data.toMap().contains("operation"))
                emit routingApplied(route);
        }
        const auto result = message.value("data").toObject();
        const bool rejected = ok && logRejections(result);
        const QString activity = activityLabel(command);
        const auto failure = message.value("failure").toObject().toVariantMap();
        if (!activity.isEmpty()) {
            if (!ok) {
                m_applicationLog.append(tr("%1 failed · %2").arg(activity, failureText(failure)), "error");
            } else if (!rejected && command != "cancel"
                       && !result.contains("operation") && !result.contains("operations")) {
                m_applicationLog.append(tr("Completed: %1").arg(activity));
            }
        }
        emit reply(id, command, ok, data, failure);
        return;
    }

    if (name == "core_logs") {
        receiveCoreLogs(message.value("data").toObject());
        return;
    }
    if (name == "operation") {
        const auto data = message.value("data").toObject();
        const auto phaseKey = message.value("phase").toString();
        const QString severity = phaseKey == "failed" ? "error" : "info";
        const auto detail = failureText(message.value("failure").toObject().toVariantMap());
        const auto coverage = data.value("coverage").toObject();
        const bool rejected = logRejections(data);
        if (!coverage.isEmpty()) {
            QString stop = coverage.value("stop").toString();
            const auto skipped = coverage.value("skipped").toInteger();
            if (stop == "fall_short" && skipped > 0)
                stop = tr("%1 skipped by deadline").arg(skipped);
            else
                stop.replace('_', ' ');
            auto summary = tr("%1 of %2 profiles attempted · %3 confirmed%4")
                .arg(coverage.value("attempted").toInteger())
                .arg(coverage.value("total").toInteger())
                .arg(coverage.value("confirmed").toInteger())
                .arg(stop.isEmpty() ? QString() : QStringLiteral(" · ") + stop);
            if (!detail.isEmpty())
                summary += QStringLiteral(" · ") + detail;
            m_applicationLog.append(summary, severity);
        } else if (!rejected || phaseKey != "completed") {
            const auto phase = operationPhase(phaseKey);
            if (!phase.isEmpty()) {
                auto summary = tr("Operation %1 · %2").arg(message.value("operation").toInteger()).arg(phase);
                if (!detail.isEmpty())
                    summary += QStringLiteral(" · ") + detail;
                m_applicationLog.append(summary, severity);
            }
        }
    } else if (name == "diagnostic") {
        m_applicationLog.append(failureText(message.value("failure").toObject().toVariantMap()), "error");
    }

    bool refresh = name == "state_changed";
    if (name == "connection") {
        const auto next = message.value("connection").toObject().toVariantMap();
        const auto oldSession = m_connection.value("active").toMap().value("session");
        const auto newSession = next.value("active").toMap().value("session");
        refresh = next.value("network") != m_connection.value("network") || oldSession != newSession;
        setConnection(next);
    } else if (!name.isEmpty()
               && (!refresh || (m_foreground && (message.value("domain") == "routing"
                                                  || message.value("domain") == "connection"
                                                  || message.value("domain") == "all")))
               && (m_foreground || (name != "scan_progress" && name != "scan_ranks"))) {
        emit eventReceived(name, message.toVariantMap());
    }
    if (refresh) {
        m_snapshotDirty = true;
        if (m_foreground && !m_snapshot && !m_snapshotTimer.isActive())
            m_snapshotTimer.start();
    }
}

bool Backend::logRejections(const QJsonObject &data)
{
    const auto rejected = data.value("rejected").toArray();
    if (rejected.isEmpty())
        return false;

    QMap<QString, int> counts;
    const auto heading = tr("Incompatible entries skipped: %1").arg(rejected.size());
    QString report = heading;
    constexpr qsizetype reportLimit = 128 * 1024;
    qsizetype included = 0;
    bool reportFull = false;
    for (const auto &value : rejected) {
        const auto entry = value.toObject();
        auto reason = entry.value("reason").toString().simplified();
        if (reason.isEmpty())
            reason = tr("Unknown reason");
        ++counts[reason];
        if (reportFull)
            continue;
        const auto link = entry.value("link").toString();
        const auto number = entry.value("entry").toInteger();
        const auto line = link.isEmpty() ? tr("Entry %1: %2").arg(number).arg(reason)
            : tr("Entry %1: %2\n  %3").arg(number).arg(link, reason);
        if (report.size() + line.size() + 1 <= reportLimit) {
            report += u'\n' + line;
            ++included;
        } else {
            reportFull = true;
        }
    }
    if (reportFull)
        report += u'\n' + tr("Additional entries omitted: %1").arg(rejected.size() - included);

    QStringList details;
    for (auto it = counts.cbegin(); it != counts.cend() && details.size() < 4; ++it)
        details.append(tr("%1 × %2").arg(it.value()).arg(it.key().left(300)));
    if (counts.size() > details.size())
        details.append(tr("Other reasons: %1").arg(counts.size() - details.size()));
    m_applicationLog.append(heading + QStringLiteral(" · ") + details.join(QStringLiteral(" · ")),
                            "warn", report);
    return true;
}

QString Backend::proxy() const
{
    return m_connection.value("active").toMap().value("proxy").toString();
}

void Backend::setConnection(const QVariantMap &connection)
{
    if (m_connection == connection)
        return;
    const QString previous = statusText(m_connection);
    m_connection = connection;
    const QString current = statusText(m_connection);
    if (!connection.isEmpty() && previous != current) {
        const auto active = connection.value("active").toMap();
        const auto health = active.value("health").toMap().value("state").toString();
        const bool failed = health == "verification_failed" || !connection.value("failure").toMap().isEmpty();
        const auto phase = connection.value("phase").toString();
        const bool recovering = phase == "recovering" || phase == "waiting_for_network";
        m_applicationLog.append(current, failed ? "error" : recovering ? "warn" : "info");
    }
    emit connectionChanged();
}

void Backend::loseBackend(const QString &message)
{
    if (!m_error.isEmpty())
        return;
    m_error = message;
    m_coreLogsEnabled = false;
    m_ready = false;
    m_capabilities.clear();
    m_requests.clear();
    m_requestedRoutes.clear();
    m_snapshotTimer.stop();
    setConnection({});
    emit readyChanged();
    if (!m_stopping) {
        m_applicationLog.append(message, "error");
        emit unavailable(message);
    }
}

void Backend::requestSnapshot(bool initial)
{
    if ((!m_foreground && !initial) || m_snapshot)
        return;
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
        return active.isEmpty() ? tr("Starting VPN") : tr("Applying connection change");
    if (phase == "recovering")
        return tr("Recovering connection");
    if (phase == "waiting_for_network")
        return tr("Waiting for network");
    if (active.isEmpty())
        return tr("Disconnected");
    const auto state = connectionIndicator(connection).marker;
    if (state == "connected")
        return tr("Connected");
    if (state == "unavailable") {
        const auto detail = failureText(health.value("failure").toMap());
        return detail.isEmpty() ? tr("Verification unavailable") : detail;
    }
    if (state == "verification_failed")
        return tr("Verification failed");
    return tr("Checking");
}

Backend::ConnectionIndicator Backend::connectionIndicator(const QVariantMap &connection)
{
    const auto indicator = connection.value("indicator").toMap();
    return {indicator.value("profile").toString(), indicator.value("state").toString()};
}
