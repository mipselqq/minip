#include "Backend.h"
#include "Desktop.h"
#include "ProfileTable.h"
#include "StatusIcon.h"

#include <QApplication>
#include <QFile>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>

static void chooseQtPlatform(const QStringList &arguments)
{
    if (qEnvironmentVariableIsSet("QT_QPA_PLATFORM") || arguments.contains("-platform")
        || arguments.contains("--platform"))
        return;

    const auto session = qgetenv("XDG_SESSION_TYPE").toLower();
    if (session == "wayland" || (session.isEmpty() && !qEnvironmentVariableIsEmpty("WAYLAND_DISPLAY")))
        qputenv("QT_QPA_PLATFORM", "wayland");
    else if (session == "x11")
        qputenv("QT_QPA_PLATFORM", "xcb");
}

int main(int argc, char **argv)
{
    QStringList launchArguments;
    for (int i = 1; i < argc; ++i)
        launchArguments.append(QString::fromLocal8Bit(argv[i]));
    chooseQtPlatform(launchArguments);
    QApplication app(argc, argv);
    app.setApplicationName("minip");
    app.setDesktopFileName("minip");
    app.setWindowIcon(StatusIcon::tray({}));
    app.setQuitOnLastWindowClosed(false);

    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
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

    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", app.arguments().contains("--tray"));
    QObject::connect(&backend, &Backend::stopped, &app, [&app, &launchArguments](bool restart) {
        if (restart) {
            auto args = launchArguments;
            args.removeAll("--tray");
            if (!QProcess::startDetached(app.applicationFilePath(), args)) {
                app.exit(1);
                return;
            }
        }
        app.quit();
    });

    engine.load(QUrl("qrc:/Main.qml"));
    if (engine.rootObjects().isEmpty())
        return 1;
    backend.start();
    return app.exec();
}
