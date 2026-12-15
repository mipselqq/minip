#include "Backend.h"
#include "Desktop.h"
#include "MinipApplication.h"
#include "ProfileTable.h"
#include "StatusIcon.h"

#include <QApplication>
#include <QDeadlineTimer>
#include <QDir>
#include <QFile>
#include <QLocalServer>
#include <QLocalSocket>
#include <QLockFile>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QStandardPaths>
#include <QThread>
#include <QTimer>
#include <memory>

static constexpr int activationTimeoutMs = 5000;
static constexpr int maxActivationBytes = 4096;

static void chooseQtPlatform(const QStringList &arguments)
{
#ifdef Q_OS_LINUX
    if (qEnvironmentVariableIsSet("QT_QPA_PLATFORM") || arguments.contains("-platform")
        || arguments.contains("--platform"))
        return;

    const auto session = qgetenv("XDG_SESSION_TYPE").toLower();
    if (session == "wayland" || (session.isEmpty() && !qEnvironmentVariableIsEmpty("WAYLAND_DISPLAY")))
        qputenv("QT_QPA_PLATFORM", "wayland");
    else if (session == "x11")
        qputenv("QT_QPA_PLATFORM", "xcb");
#else
    Q_UNUSED(arguments);
#endif
}

static bool forwardActivation(const QString &address, const QByteArray &token, QDeadlineTimer deadline)
{
    QLocalSocket client;
    client.connectToServer(address);
    if (!client.waitForConnected(deadline.remainingTime()))
        return false;
    const QByteArray request = token.left(maxActivationBytes - 1) + '\n';
    if (client.write(request) != request.size())
        return false;
    while (client.bytesToWrite()) {
        if (!client.waitForBytesWritten(deadline.remainingTime()))
            return false;
    }
    return (client.bytesAvailable() || client.waitForReadyRead(deadline.remainingTime()))
        && client.read(1) == "1";
}

static void receiveActivations(QLocalServer &server, Desktop &desktop, const Backend &backend)
{
    const auto accept = [&] {
        while (auto *client = server.nextPendingConnection()) {
            if (client->state() != QLocalSocket::ConnectedState) {
                client->deleteLater();
                continue;
            }
            client->setReadBufferSize(maxActivationBytes);
            QObject::connect(client, &QLocalSocket::disconnected, client, &QObject::deleteLater);
            QTimer::singleShot(activationTimeoutMs, client, &QLocalSocket::abort);
            const auto activate = [client, &desktop, &backend] {
                if (backend.stopping()) {
                    client->abort();
                    return;
                }
                if (!client->canReadLine()) {
                    if (client->bytesAvailable() >= maxActivationBytes)
                        client->abort();
                    return;
                }
                const QByteArray token = client->readLine().chopped(1);
                const bool wayland = !token.isEmpty() && QGuiApplication::platformName().startsWith("wayland");
                if (wayland)
                    qputenv("XDG_ACTIVATION_TOKEN", token);
                emit desktop.showWindow();
                if (wayland)
                    qunsetenv("XDG_ACTIVATION_TOKEN");
                client->write("1");
                client->disconnectFromServer();
            };
            QObject::connect(client, &QLocalSocket::readyRead, &desktop, activate);
            activate();
        }
    };
    QObject::connect(&server, &QLocalServer::newConnection, &desktop, accept);
    accept();
}

// Qt Wayland exposes the window synchronously for each new size. Qt Quick
// then also renders the queued update, and the next configure can force a
// further swap to finish that frame. Deliver just the latest resize expose
// at the compositor-paced update, retaining Qt Quick's synchronous render.
class WaylandResizeFilter final : public QObject
{
    QSize exposedSize;
    std::unique_ptr<QEvent> pendingExpose;

    bool eventFilter(QObject *target, QEvent *event) override
    {
        auto *window = static_cast<QQuickWindow *>(target);
        switch (event->type()) {
        case QEvent::Hide:
            exposedSize = {};
            pendingExpose.reset();
            break;
        case QEvent::Expose: {
            const QSize size = window->isExposed() ? window->size() : QSize();
            const bool resized = !exposedSize.isEmpty() && !size.isEmpty() && size != exposedSize;
            exposedSize = size;
            // First exposure, obscuring and same-size frame barriers must run immediately.
            if (!resized) {
                pendingExpose.reset();
                break;
            }
            pendingExpose.reset(event->clone());
            window->requestUpdate();
            return true;
        }
        case QEvent::UpdateRequest:
            if (auto expose = std::move(pendingExpose)) {
                QCoreApplication::sendEvent(window, expose.get());
                return true;
            }
            break;
        default:
            break;
        }
        return false;
    }
};

static int runApplication(QApplication &app, QLocalServer &activation, bool &restartRequested)
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    const bool startInTray = app.arguments().contains("--tray") && desktop.trayAvailable();
    backend.setForeground(!startInTray);
    // Let the child initialize while Qt loads components and builds the window.
    backend.start();

    QQmlApplicationEngine engine;
#ifdef Q_OS_LINUX
    if (qEnvironmentVariableIsEmpty("QT_QUICK_CONTROLS_STYLE")) {
        const bool kde = qEnvironmentVariable("XDG_CURRENT_DESKTOP").split(':').contains("KDE");
        if (kde) {
            for (const auto &path : engine.importPathList()) {
                if (QFile::exists(path + "/org/kde/desktop/qmldir")) {
                    QQuickStyle::setStyle("org.kde.desktop");
                    QQuickStyle::setFallbackStyle("Fusion");
                    break;
                }
            }
        }
        if (QQuickStyle::name().isEmpty())
            QQuickStyle::setStyle("Fusion");
    }
#endif

    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", startInTray);
    QObject::connect(&backend, &Backend::stopped, &app, [&](bool restart) {
        restartRequested = restart;
        app.quit();
    });

    engine.load(QUrl("qrc:/Main.qml"));
    if (engine.rootObjects().isEmpty())
        return 1;
#ifdef Q_OS_MACOS
    auto *mainWindow = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
    QObject::connect(&app, &QGuiApplication::applicationStateChanged, mainWindow,
                     [&, mainWindow, initial = startInTray](Qt::ApplicationState state) mutable {
        if (state == Qt::ApplicationActive && !initial && !backend.stopping()
            && mainWindow && !mainWindow->isVisible())
            emit desktop.showWindow();
        initial = false;
    });
#endif
    WaylandResizeFilter resizeFilter;
    if (QGuiApplication::platformName().startsWith("wayland")) {
        if (auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first()))
            window->installEventFilter(&resizeFilter);
    }
    receiveActivations(activation, desktop, backend);
    return app.exec();
}

int main(int argc, char **argv)
{
    QStringList launchArguments;
    for (int i = 1; i < argc; ++i)
        launchArguments.append(QString::fromLocal8Bit(argv[i]));
    chooseQtPlatform(launchArguments);
    const QByteArray token = qgetenv("XDG_ACTIVATION_TOKEN");
    MinipApplication app(argc, argv);
    app.setApplicationName("minip");
    app.setDesktopFileName("minip");
    app.setWindowIcon(StatusIcon::tray({}));
    app.setQuitOnLastWindowClosed(false);

    const QString runtime = QStandardPaths::writableLocation(QStandardPaths::RuntimeLocation);
    if (runtime.isEmpty() || !QDir().mkpath(runtime)) {
        qCritical("Cannot locate the runtime directory for minip.");
        return 1;
    }
    const QString address = runtime + "/minip.sock";
    QLockFile lock(runtime + "/minip.lock");
    lock.setStaleLockTime(0);
    QDeadlineTimer deadline(activationTimeoutMs);
    while (!lock.tryLock()) {
        if (lock.error() != QLockFile::LockFailedError || deadline.hasExpired()) {
            qCritical("Cannot reach the running instance of minip or acquire its lock.");
            return 1;
        }
        if (launchArguments.contains("--tray") || forwardActivation(address, token, deadline))
            return 0;
        QThread::msleep(25);
    }

    QLocalServer activation;
    activation.setSocketOptions(QLocalServer::UserAccessOption);
    // Only the lock holder may remove the socket left by a crashed process.
    QLocalServer::removeServer(address);
    if (!activation.listen(address)) {
        qCritical() << "Cannot listen for minip activation:" << activation.errorString();
        return 1;
    }

    bool restart = false;
    const int result = runApplication(app, activation, restart);
    if (!restart)
        return result;

    activation.close();
    lock.unlock();
    launchArguments.removeAll("--tray");
    if (!QProcess::startDetached(app.applicationFilePath(), launchArguments)) {
        qCritical("Could not restart minip.");
        return 1;
    }
    return result;
}
