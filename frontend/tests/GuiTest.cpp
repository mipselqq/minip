#include "Backend.h"
#include "Desktop.h"
#include "LogModel.h"
#include "MinipApplication.h"
#include "ProfileTable.h"
#include "StatusIcon.h"

#include <QApplication>
#include <QMenu>
#include <QQmlApplicationEngine>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlExpression>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QScreen>
#include <QTemporaryDir>
#include <chrono>
#include <mutex>
#include <QtTest>

static QVariant evaluate(QObject *object, const QString &script)
{
    QQmlExpression expression(qmlContext(object), object, script);
    const auto value = expression.evaluate();
    if (expression.hasError())
        qFatal() << expression.error().toString();
    return value;
}

static void wheel(QQuickWindow *window, QQuickItem *list, QPoint pixels, QPoint angle,
                  Qt::ScrollPhase phase, Qt::KeyboardModifiers modifiers = Qt::NoModifier)
{
    const QPointF point = list->mapToScene(QPointF(list->width() / 2, list->height() / 2));
    QWheelEvent event(point, window->mapToGlobal(point.toPoint()), pixels, angle,
                      Qt::NoButton, modifiers, phase, false);
    QCoreApplication::sendEvent(window, &event);
}

class GuiTest : public QObject
{
    Q_OBJECT
private slots:
    void essentialPaths();
    void mousePressActivation();
    void columnFilters();
    void incompatibleBackend();
    void stdoutClosure();
    void startupWindow_data();
    void startupWindow();
    void backgroundWindow();
    void connectionModes();
    void connectionTests();
    void groupSelection();
    void subscriptionRemoval();
    void dialogConfirmation();
    void routingEditor();
    void liveRanks_data();
    void liveRanks();
    void benchmark();
};

void GuiTest::mousePressActivation()
{
    QQmlEngine engine;
    QQmlComponent component(&engine);
    component.setData(R"(
        import QtQuick
        import QtQuick.Controls
        ApplicationWindow {
            width: 400; height: 300; visible: true
            property int clicks: 0
            property int menuClicks: 0
            property int rightClicks: 0
            property int doubleTaps: 0
            property int drags: 0
            Button {
                objectName: "button"; x: 10; y: 10; text: "Button"
                onClicked: ++clicks
            }
            CheckBox { objectName: "check"; x: 140; y: 10; text: "Check" }
            ComboBox { objectName: "combo"; x: 10; y: 65; model: ["First", "Second"] }
            SpinBox { objectName: "spin"; x: 140; y: 65; editable: true }
            Button {
                objectName: "menuButton"; x: 10; y: 122; text: "Menu"
                onClicked: menu.open()
                Menu {
                    id: menu; objectName: "menu"; y: parent.height
                    MenuItem { objectName: "menuItem"; text: "Action"; onTriggered: ++menuClicks }
                }
            }
            ItemDelegate {
                objectName: "row"; x: 160; y: 205; text: "Server"
                TapHandler { onDoubleTapped: ++doubleTaps }
            }
            Rectangle {
                objectName: "dragTarget"; x: 140; y: 128; width: 82; height: 35
                MouseArea {
                    anchors.fill: parent
                    drag.target: parent
                    onReleased: ++drags
                }
            }
            Item {
                objectName: "rightTarget"; x: 245; y: 128; width: 85; height: 35
                PressTapHandler { acceptedButtons: Qt.RightButton; onActivated: ++rightClicks }
            }
        }
    )", QUrl::fromLocalFile(QStringLiteral(APP_DIR "/MousePressActivationTest.qml")));
    QScopedPointer<QObject> root(component.create());
    QVERIFY2(root, qPrintable(component.errorString()));
    auto *window = qobject_cast<QQuickWindow *>(root.get());
    QVERIFY(window && QTest::qWaitForWindowActive(window));
    const auto at = [](QQuickItem *item) {
        return item->mapToScene(QPointF(item->width() / 2, item->height() / 2)).toPoint();
    };
    auto *button = window->findChild<QQuickItem *>("button");
    auto *check = window->findChild<QQuickItem *>("check");
    auto *combo = window->findChild<QQuickItem *>("combo");
    auto *menuButton = window->findChild<QQuickItem *>("menuButton");
    auto *menu = window->findChild<QObject *>("menu");
    auto *dragTarget = window->findChild<QQuickItem *>("dragTarget");
    auto *rightTarget = window->findChild<QQuickItem *>("rightTarget");
    QVERIFY(button && check && combo && menuButton && menu && dragTarget && rightTarget);

    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(button));
    QCOMPARE(window->property("clicks").toInt(), 1);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(check));
    QCOMPARE(window->property("clicks").toInt(), 1);
    QVERIFY(!check->property("checked").toBool());
    button->forceActiveFocus();
    QTest::keyPress(window, Qt::Key_Space);
    QCOMPARE(window->property("clicks").toInt(), 1);
    QTest::keyRelease(window, Qt::Key_Space);
    QCOMPARE(window->property("clicks").toInt(), 2);

    QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, at(button));
    QCOMPARE(window->property("clicks").toInt(), 4);

    button->setEnabled(false);
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, at(button));
    QCOMPARE(window->property("clicks").toInt(), 4);
    button->setEnabled(true);

    auto *row = window->findChild<QQuickItem *>("row");
    QVERIFY(row);
    QTest::mouseDClick(window, Qt::LeftButton, Qt::NoModifier, at(row));
    QCOMPARE(window->property("doubleTaps").toInt(), 1);

    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(check));
    QVERIFY(check->property("checked").toBool());
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(check));
    QVERIFY(check->property("checked").toBool());
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(combo));
    QVERIFY(evaluate(combo, "popup.visible").toBool());
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(combo));
    QVERIFY(evaluate(combo, "popup.visible").toBool());
    evaluate(combo, "popup.close()");

    auto *spin = window->findChild<QQuickItem *>("spin");
    QVERIFY(spin);
    auto *up = qvariant_cast<QQuickItem *>(evaluate(spin, "up.indicator"));
    auto *down = qvariant_cast<QQuickItem *>(evaluate(spin, "down.indicator"));
    QVERIFY(up && down);
    QSignalSpy steps(spin, SIGNAL(valueModified()));
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(up));
    QCOMPARE(spin->property("value").toInt(), 1);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(up));
    QCOMPARE(steps.size(), 1);
    QVERIFY(!evaluate(spin, "up.pressed").toBool());
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(up));
    QTRY_VERIFY_WITH_TIMEOUT(steps.size() > 2, 1500);
    const int heldValue = spin->property("value").toInt();
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(up));
    QCOMPARE(spin->property("value").toInt(), heldValue);
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(down));
    QCOMPARE(spin->property("value").toInt(), heldValue - 1);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(down));
    QCOMPARE(spin->property("value").toInt(), heldValue - 1);

    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(menuButton));
    QTRY_VERIFY(menu->property("opened").toBool());
    auto *item = menu->findChild<QQuickItem *>("menuItem");
    QVERIFY(item);
    QTest::mouseMove(window, at(item));
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(item));
    QCOMPARE(window->property("menuClicks").toInt(), 0);
    QVERIFY(menu->property("opened").toBool());
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, at(item));
    QCOMPARE(window->property("menuClicks").toInt(), 1);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(menuButton));
    QCOMPARE(window->property("menuClicks").toInt(), 1);

    QTest::mousePress(window, Qt::RightButton, Qt::NoModifier, at(rightTarget));
    QCOMPARE(window->property("rightClicks").toInt(), 1);
    QTest::mouseRelease(window, Qt::RightButton, Qt::NoModifier, at(rightTarget));
    QCOMPARE(window->property("rightClicks").toInt(), 1);

    const auto initial = at(dragTarget);
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, initial);
    QTest::mouseMove(window, initial + QPoint(25, 30));
    QTest::mouseMove(window, initial + QPoint(45, 50));
    QVERIFY(at(dragTarget) != initial);
    QCOMPARE(window->property("drags").toInt(), 0);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, at(dragTarget));
    QCOMPARE(window->property("drags").toInt(), 1);

    QMenu widgetMenu;
    auto *action = widgetMenu.addAction("Action");
    QSignalSpy triggered(action, &QAction::triggered);
    widgetMenu.popup(window->mapToGlobal(QPoint(50, 200)));
    QTRY_VERIFY(widgetMenu.isVisible());
    const auto actionPoint = widgetMenu.actionGeometry(action).center();
    QTest::mousePress(&widgetMenu, Qt::LeftButton, Qt::NoModifier, actionPoint);
    QCOMPARE(triggered.count(), 1);
    QTest::mouseRelease(&widgetMenu, Qt::LeftButton, Qt::NoModifier, actionPoint);
    QCOMPARE(triggered.count(), 1);
}

void GuiTest::columnFilters()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());
    qputenv("TEST_UI_STATE_FILE", directory.filePath("ui.json").toUtf8());
    const auto resetEnv = qScopeGuard([] { qunsetenv("TEST_UI_STATE_FILE"); });

    for (int launch = 0; launch < 3; ++launch) {
        Backend backend;
        Desktop desktop(backend);
        ProfileTable profiles(backend);
        QQmlApplicationEngine engine;
        engine.addImageProvider("status", new StatusIcon);
        engine.rootContext()->setContextProperty("backend", &backend);
        engine.rootContext()->setContextProperty("desktop", &desktop);
        engine.rootContext()->setContextProperty("profileTable", &profiles);
        engine.rootContext()->setContextProperty("startInTray", false);
        engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
        auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
        QVERIFY(window);
        auto *view = window->findChild<QObject *>("profiles");
        auto *sidebar = window->findChild<QObject *>("sidebar");
        auto *emptyMessage = window->findChild<QQuickItem *>("profileTableEmpty");
        QVERIFY(view && sidebar && emptyMessage);
        backend.start();
        QTRY_VERIFY(window->property("loadedUi").toBool());
        auto *headerStrip = window->findChild<QQuickItem *>("headerStrip");
        QVERIFY(headerStrip);
        const auto findIndicator = [](const auto &find, QQuickItem *item) -> QQuickItem * {
            if (item->objectName() == "columnFilterIndicator3")
                return item;
            for (auto *child : item->childItems()) {
                if (auto *indicator = find(find, child))
                    return indicator;
            }
            return nullptr;
        };
        auto *nameIndicator = findIndicator(findIndicator, headerStrip);
        QVERIFY(nameIndicator);
        QCOMPARE(sidebar->property("count").toInt(), 2);

        if (launch == 0) {
            const int total = profiles.rowCount();
            const auto cells = profiles.data(profiles.index(profiles.indexOf("p1")),
                                             profiles.roleNames().key("cells")).toList();
            QCOMPARE(cells.size(), 9);
            for (int column = 0; column < cells.size(); ++column) {
                const auto term = cells.at(column).toString().toUpper();
                QVERIFY(!term.isEmpty());
                profiles.filter(column, term);
                QVERIFY(profiles.indexOf("p1") >= 0);
                const int matching = profiles.rowCount();
                profiles.filter(column, "!" + term);
                QCOMPARE(profiles.indexOf("p1"), -1);
                QCOMPARE(profiles.rowCount(), total - matching);
                profiles.clearFilters();
            }

            backend.request("test_profile_names", {{"names", QVariantMap{
                {"p2", "!LTE &Германия"}, {"p3", "LTE&Германия"}, {"p4", "Германия"},
                {"p6", "VPN &Германия"}, {"p7", "LTE Франция"}, {"p8", "!LTE-X &Германия"}
            }}});
            QTRY_COMPARE(profiles.profile("p2").value("name").toString(), "!LTE &Германия");
            profiles.filter(3, "!LTE & Германия");
            QCOMPARE(profiles.matching(), (QVariantList{"p4", "p6"}));
            profiles.filter(3, "!LTE&Германия");
            QCOMPARE(profiles.matching(), (QVariantList{"p4", "p6"}));
            profiles.filter(3, "!LTE & \"&Германия\"");
            QCOMPARE(profiles.matching(), QVariantList{"p6"});
            profiles.filter(3, "!\"!LTE \" & \" &Германия\"");
            QCOMPARE(profiles.matching(), (QVariantList{"p6", "p8"}));
            profiles.filter(3, "\"!LTE \"");
            QCOMPARE(profiles.matching(), QVariantList{"p2"});
            profiles.clearFilters();

            profiles.setGrouped(true);
            evaluate(view, "editFilter(3, 'test')");
            QCOMPARE(profiles.rowCount(), 0);
            QCOMPARE(sidebar->property("count").toInt(), 2);
            QTRY_VERIFY(emptyMessage->isVisible());
            QCOMPARE(emptyMessage->property("text").toString(), "No servers match the active filters.");
            evaluate(view, "editFilter(3, '!')");
            QCOMPARE(profiles.rowCount(), total + 2);
            QVERIFY(!nameIndicator->isVisible());
            evaluate(view, "editFilter(3, '!sAmPlE 0 & \"Sample 1\"'); editFilter(4, '40.0 ms')");
        }

        QVERIFY(profiles.grouped());
        QVERIFY(!view->property("filtersVisible").toBool());
        if (launch < 2) {
            QCOMPARE(profiles.matching(), QVariantList{"p1"});
            QCOMPARE(profiles.rowCount(), 2);
            QCOMPARE(profiles.keyAt(0), "group:a");
            QCOMPARE(profiles.groupIndex("b"), -1);
            QCOMPARE(view->property("filterCount").toInt(), 2);
            QVERIFY(nameIndicator->isVisible());
            evaluate(view, "showFilters()");
            auto *editor = window->activeFocusItem();
            QVERIFY(editor);
            QCOMPARE(editor->objectName(), "columnFilter3");
            QCOMPARE(editor->property("text").toString(), "!sAmPlE 0 & \"Sample 1\"");
            evaluate(view, "hideFilters()");
            if (launch == 1) {
                QVERIFY(QTest::qWaitForWindowActive(window));
                auto *tooltip = nameIndicator->findChild<QObject *>("columnFilterTip");
                auto *hover = nameIndicator->findChild<QObject *>("columnFilterHover");
                QVERIFY(tooltip && hover);
                QTest::mouseMove(window, QPoint(1, 1));
                QTest::mouseMove(window, nameIndicator->mapToScene(
                    QPointF(nameIndicator->width() / 2, nameIndicator->height() / 2)).toPoint());
                QTRY_VERIFY_WITH_TIMEOUT(hover->property("hovered").toBool(), 2000);
                QTRY_VERIFY_WITH_TIMEOUT(tooltip->property("visible").toBool(), 2000);
                auto *tipLabel = tooltip->property("contentItem").value<QQuickItem *>();
                QVERIFY(tipLabel);
                QCOMPARE(tipLabel->property("text").toString(),
                         "Filtered by \"!sAmPlE 0 & \"Sample 1\"\" rule");
                evaluate(view, "clearFilters()");
            }
        } else {
            QCOMPARE(view->property("filterCount").toInt(), 0);
            QVERIFY(!nameIndicator->isVisible());
            QVERIFY(profiles.groupIndex("a") >= 0 && profiles.groupIndex("b") >= 0);
        }
        QSignalSpy stopped(&backend, &Backend::stopped);
        evaluate(window, "closeApplication(true)");
        QTRY_COMPARE(stopped.count(), 1);
        QVERIFY(stopped.at(0).at(0).toBool());
    }
}

void GuiTest::dialogConfirmation()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    backend.start();
    QTRY_VERIFY(profiles.rowCount() > 0);
    QVERIFY(QTest::qWaitForWindowActive(window));

    // Escaping line breaks alone takes this request past the mock's 1 MiB limit.
    backend.copy(QString(600000, '\n') + "end");
    evaluate(window, "paste('')");
    QTRY_VERIFY(!evaluate(window, "problem").toString().isEmpty());
    QVERIFY(backend.ready());
    QVERIFY(!evaluate(window, "clipboardDialog.visible").toBool());
    evaluate(window, "problem = ''");

    evaluate(window, "clipboardDialog.inspect('https://example.invalid/delayed')");
    evaluate(window, "subscriptionDialog.edit('a', 'https://example.invalid/new')");
    QSignalSpy replies(&backend, &Backend::reply);
    const int release = backend.request("test_release_preview");
    QTRY_VERIFY(std::any_of(replies.cbegin(), replies.cend(), [release](const auto &reply) {
        return reply.at(0).toInt() == release;
    }));
    QCOMPARE(evaluate(window, "subscriptionDialog.group").toString(), "a");
    QCOMPARE(evaluate(window, "url.text").toString(), "https://example.invalid/new");
    auto *subscriptionWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "subscriptionDialog"));
    QVERIFY(subscriptionWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), subscriptionWindow);
    QCOMPARE(subscriptionWindow->transientParent(), window);
    QTest::keyClick(subscriptionWindow, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "subscriptionDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    evaluate(window, "groupDialog.edit()");
    auto *groupWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "groupDialog"));
    QVERIFY(groupWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), groupWindow);
    QCOMPARE(groupWindow->transientParent(), window);
    QTest::keyClick(groupWindow, Qt::Key_Return);
    QVERIFY(groupWindow->isVisible());
    QTest::keyClick(groupWindow, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "groupDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    evaluate(window, "clipboardDialog.edit('vless://synthetic', 0)");
    auto *importWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "clipboardDialog"));
    QVERIFY(importWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), importWindow);
    QCOMPARE(importWindow->transientParent(), window);
    QTest::keyClick(importWindow, Qt::Key_Return);
    QTRY_VERIFY(!evaluate(window, "clipboardDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);
    QTRY_COMPARE(backend.state().value("groups").toList().size(), 3);

    QVERIFY(!window->findChild<QQuickWindow *>("advanced"));
    const int initialWidth = window->width();
    window->setWidth(window->minimumWidth());
    evaluate(window, "editSettings()");
    auto *advanced = window->findChild<QQuickWindow *>("advanced");
    QVERIFY(advanced);
    QTRY_COMPARE(QGuiApplication::focusWindow(), advanced);
    QCOMPARE(advanced->transientParent(), window);
    QCOMPARE(advanced->modality(), Qt::WindowModal);
    QVERIFY(advanced->screen()->availableGeometry().contains(advanced->geometry()));
    auto *preferredCore = advanced->findChild<QQuickItem *>("preferredCore");
    QVERIFY(preferredCore);
    const auto midpoint = [](QQuickItem *item) {
        return item->mapToScene(QPointF(item->width() / 2, item->height() / 2)).toPoint();
    };
    QTRY_COMPARE(advanced->property("happAgent").toString(), "Happ/mock-preview");
    auto *parallelism = advanced->findChild<QObject *>("refreshParallelism");
    auto *restoreGeneral = advanced->findChild<QObject *>("restoreGeneralDefaults");
    auto *blockQuic = advanced->findChild<QObject *>("blockQuic");
    QVERIFY(parallelism && restoreGeneral && blockQuic);
    QVERIFY(!blockQuic->property("checked").toBool());
    QVERIFY(QMetaObject::invokeMethod(blockQuic, "click"));
    QVERIFY(blockQuic->property("checked").toBool());
    QCOMPARE(parallelism->property("value").toInt(), 20);
    QCOMPARE(parallelism->property("from").toInt(), 1);
    QCOMPARE(parallelism->property("to").toInt(), 64);
    parallelism->setProperty("value", 7);
    QVERIFY(QMetaObject::invokeMethod(parallelism, "valueModified"));
    QVERIFY(QMetaObject::invokeMethod(restoreGeneral, "clicked"));
    QVERIFY(!blockQuic->property("checked").toBool());
    QVERIFY(QMetaObject::invokeMethod(blockQuic, "click"));
    QCOMPARE(parallelism->property("value").toInt(), 20);
    parallelism->setProperty("value", 3);
    QVERIFY(QMetaObject::invokeMethod(parallelism, "valueModified"));
    QTest::mouseClick(advanced, Qt::LeftButton, Qt::NoModifier, midpoint(preferredCore));
    QTRY_VERIFY(evaluate(preferredCore, "popup.opened").toBool());
    const QStringList expectedTips = {"Choose for XHTTP", "Choose for Hysteria 2", "Choose for Snell"};
    QObject *previousTip = nullptr;
    QQuickItem *singBox = nullptr;
    for (const int index : {0, 2, 1}) {
        const QString item = QString("typeof popup.itemAt === 'function' ? popup.itemAt(%1) "
                                     ": popup.contentItem.itemAtIndex(%1)").arg(index);
        QQuickItem *option = nullptr;
        QTRY_VERIFY((option = qvariant_cast<QQuickItem *>(evaluate(preferredCore, item))));
        auto *tip = option->findChild<QObject *>("coreOptionTip");
        QVERIFY(tip);
        QTRY_VERIFY(option->isVisible() && option->window() && option->window()->isExposed());
        QTest::mouseMove(option->window(), midpoint(option));
        QTRY_VERIFY(tip->property("opened").toBool());
        QVERIFY(tip->property("text").toString().startsWith(expectedTips.at(index)));
        auto *tipContent = qvariant_cast<QQuickItem *>(tip->property("contentItem"));
        QVERIFY(tipContent);
        QVERIFY(tipContent->mapToGlobal(QPointF()).x() > option->mapToGlobal(QPointF(option->width(), 0)).x());
        if (previousTip)
            QTRY_VERIFY(!previousTip->property("visible").toBool());
        previousTip = tip;
        QCOMPARE(preferredCore->property("currentValue").toString(), "xray");
        if (index == 1)
            singBox = option;
    }
    QVERIFY(singBox);
    QPointer<QQuickWindow> popupWindow(singBox->window());
    const auto optionPoint = midpoint(singBox);
    QTest::mousePress(popupWindow, Qt::LeftButton, Qt::NoModifier, optionPoint);
    QCOMPARE(preferredCore->property("currentValue").toString(), "sing_box");
    QTest::mouseRelease(popupWindow ? popupWindow.data() : advanced, Qt::LeftButton, Qt::NoModifier, optionPoint);
    QTRY_COMPARE(preferredCore->property("currentValue").toString(), "sing_box");
    QTRY_VERIFY(!evaluate(preferredCore, "popup.visible").toBool());
    auto *automatic = advanced->findChild<QObject *>("autoRefreshRulesets");
    auto *interval = advanced->findChild<QObject *>("rulesetRefreshInterval");
    auto *restoreRouting = advanced->findChild<QObject *>("restoreRoutingDefaults");
    QVERIFY(automatic && interval && restoreRouting);
    QCOMPARE(interval->property("value").toInt(), 3600);
    interval->setProperty("value", 7200);
    QVERIFY(QMetaObject::invokeMethod(interval, "valueModified"));
    QVERIFY(QMetaObject::invokeMethod(restoreRouting, "clicked"));
    QCOMPARE(interval->property("value").toInt(), 3600);
    interval->setProperty("value", 1800);
    QVERIFY(QMetaObject::invokeMethod(interval, "valueModified"));
    automatic->setProperty("checked", true);
    QVERIFY(QMetaObject::invokeMethod(automatic, "toggled"));
    QTest::keyClick(advanced, Qt::Key_Return);
    QTRY_VERIFY(!advanced->isVisible());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);
    window->setWidth(initialWidth);
    QTRY_COMPARE(backend.state().value("settings").toMap().value("preferred_core").toString(), "sing_box");
    QVERIFY(backend.state().value("settings").toMap().value("block_quic").toBool());
    QCOMPARE(backend.state().value("settings").toMap().value("refresh_parallelism").toInt(), 3);
    QVERIFY(backend.state().value("settings").toMap().value("auto_refresh_rulesets").toBool());
    QCOMPARE(backend.state().value("settings").toMap().value("ruleset_refresh_interval_secs").toInt(), 1800);

    backend.request("preview_import", {{"path", "/tmp/mock.minip"}});
    auto *replaceWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "confirmation"));
    QVERIFY(replaceWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), replaceWindow);
    QCOMPARE(replaceWindow->transientParent(), window);
    QTest::keyClick(replaceWindow, Qt::Key_Enter, Qt::KeypadModifier);
    QTRY_VERIFY(profiles.grouped());

    backend.shutdown(false);
    QTRY_VERIFY(!backend.ready());
}

void GuiTest::routingEditor()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    backend.start();
    QTRY_VERIFY(profiles.rowCount() > 0);
    QVERIFY(QTest::qWaitForWindowActive(window));

    QVERIFY(!window->findChild<QQuickWindow *>("routingEditor"));
    backend.request("apply_routing", {{"route", "custom"}});
    QTRY_COMPARE(desktop.appliedPolicy(), "custom");
    evaluate(window, "editRouting()");
    auto *editor = window->findChild<QQuickWindow *>("routingEditor");
    auto *rules = editor ? editor->findChild<QQuickItem *>("routingRules") : nullptr;
    QVERIFY(rules);
    QCOMPARE(editor->property("routeId").toString(), "custom");
    QTRY_COMPARE(QGuiApplication::focusWindow(), editor);
    QCOMPARE(editor->transientParent(), window);
    QCOMPARE(editor->modality(), Qt::WindowModal);
    QCOMPARE(rules->window(), editor);
    const auto screen = editor->screen()->availableGeometry();
    QVERIFY(screen.contains(editor->geometry()));
    QVERIFY(editor->width() >= qMin(1100, screen.width() - 48));
    QVERIFY(editor->height() >= qMin(800, screen.height() - 80));
    rules->setProperty("text", "default direct");
    rules->setProperty("cursorPosition", 14);
    rules->forceActiveFocus();
    QTRY_COMPARE(editor->activeFocusItem(), rules);
    QTest::keyClick(editor, Qt::Key_Return);
    QCOMPARE(rules->property("text").toString(), "default direct\n");
    QVERIFY(editor->isVisible());
    auto *popup = editor->findChild<QQuickWindow *>("routingRulesetPreview");
    QVERIFY(popup && !popup->isVisible());
    QCOMPARE(popup->transientParent(), editor);
    QVERIFY(popup->flags().testFlag(Qt::WindowDoesNotAcceptFocus));
    auto *preview = popup->findChild<QQuickItem *>("resolvedRules");
    auto *embed = popup->findChild<QQuickItem *>("embedRuleset");
    QVERIFY(preview && preview->property("readOnly").toBool() && embed);
    QCOMPARE(preview->window(), popup);
    QTRY_VERIFY(rules->width() > editor->width() - 80);
    const auto fullWidth = rules->width();
    const QString draft = "default direct\n[proxy]\nsrs:https://example.invalid/first.srs\n  srs:https://example.invalid/"
        + QString(110, 'a') + "/rules.srs\nkeyword:later\n";
    rules->setProperty("text", draft);
    auto *copyHelp = editor->findChild<QObject *>("copyRoutingHelp");
    QVERIFY(copyHelp && QMetaObject::invokeMethod(copyHelp, "clicked"));
    QCOMPARE(backend.clipboard(), "Guide from backend\nCurrent configuration:\n" + draft);
    QCOMPARE(rules->property("text").toString(), draft);
    auto *refresh = editor->findChild<QQuickItem *>("refreshRulesets");
    QVERIFY(refresh && refresh->isVisible());
    const auto link = evaluate(rules, "positionToRectangle(text.indexOf('rules.srs') + 3)").toRectF();
    QTest::mouseMove(editor, rules->mapToScene(link.center()).toPoint());
    QTRY_VERIFY(evaluate(editor, "hoveredLine === 4 && rulesets.length === 2 && rulesets[1].rules === null").toBool());
    QTRY_VERIFY(popup->isExposed());
    QCOMPARE(QGuiApplication::focusWindow(), editor);
    // Wayland reports parent-relative popup positions, including negative offsets.
    if (!QGuiApplication::platformName().startsWith("wayland"))
        QVERIFY(screen.contains(popup->geometry()));
    auto *configField = editor->findChild<QQuickItem *>("routingRulesScroll");
    auto *previewField = popup->findChild<QQuickItem *>("resolvedRulesScroll");
    QVERIFY(configField && previewField);
    const auto aligned = [&] {
        return popup->x() <= editor->x()
            && qAbs(configField->mapToGlobal(QPointF()).y() - previewField->mapToGlobal(QPointF()).y()) <= 1;
    };
    QTRY_VERIFY(aligned());
    QCOMPARE(rules->width(), fullWidth);
    const auto previewSize = popup->size();
    if (screen.height() >= 900)
        QCOMPARE(previewSize.height(), 630);
    else
        QVERIFY(previewSize.height() > 420 && previewSize.height() <= 630);
    QVERIFY(!embed->isEnabled());
    QTest::mouseMove(editor, QPoint(2, 2));
    QTRY_VERIFY(!popup->isVisible());
    QVERIFY(QMetaObject::invokeMethod(refresh, "clicked"));
    QTRY_VERIFY(evaluate(editor, "refreshRequest === 0 && refreshOperation === 0").toBool());
    QTest::mouseMove(editor, rules->mapToScene(link.center()).toPoint());
    QTRY_VERIFY(evaluate(editor, "previewEntry?.rules?.startsWith('suffix:youtube.com')").toBool());
    QCOMPARE(rules->property("text").toString(), draft);
    QCOMPARE(popup->size(), previewSize);
    QVERIFY(embed->isVisible() && embed->isEnabled());
    QTRY_VERIFY(popup->isExposed());
    // Catch even a single hide or empty text change while crossing a gap.
    QSignalSpy visibility(popup, &QWindow::visibleChanged);
    QSignalSpy textChanges(preview, SIGNAL(textChanged()));
    QVERIFY(textChanges.isValid());
    const auto position = popup->position();
    const auto first = evaluate(rules, "positionToRectangle(text.indexOf('first.srs'))").toRectF();
    const auto second = evaluate(rules, "positionToRectangle(text.lastIndexOf('srs:') + 1)").toRectF();
    QTest::mouseMove(editor, rules->mapToScene(QPointF(rules->width() - 20, first.center().y())).toPoint());
    QTest::qWait(50);
    QCOMPARE(preview->property("text").toString(), "suffix:youtube.com\nip:192.0.2.0/24");
    QTest::mouseMove(editor, rules->mapToScene(first.center()).toPoint());
    QTRY_COMPARE(editor->property("hoveredLine").toInt(), 3);
    QCOMPARE(preview->property("text").toString(), "domain:first.invalid");
    QTest::mouseMove(editor, rules->mapToScene(second.center()).toPoint());
    QTRY_COMPARE(editor->property("hoveredLine").toInt(), 4);
    QCOMPARE(preview->property("text").toString(), "suffix:youtube.com\nip:192.0.2.0/24");
    QCOMPARE(popup->size(), previewSize);
    QCOMPARE(popup->position(), position);
    QVERIFY(aligned());
    QCOMPARE(visibility.count(), 0);
    QCOMPARE(textChanges.count(), 2);
    const auto plain = evaluate(rules, "positionToRectangle(text.indexOf('keyword:later'))").toRectF();
    QTest::mouseMove(editor, rules->mapToScene(plain.center()).toPoint());
    QTRY_VERIFY(!popup->isVisible());
    QTest::mouseMove(editor, rules->mapToScene(second.center()).toPoint());
    QTRY_COMPARE(editor->property("hoveredLine").toInt(), 4);
    QTRY_VERIFY(popup->isExposed());
    QTRY_VERIFY(aligned());
    QTest::mouseMove(editor, QPoint(2, 2));
    const auto embedPoint = embed->mapToScene(embed->boundingRect().center()).toPoint();
    QTest::mouseMove(popup, embedPoint);
    QTest::qWait(350);
    QVERIFY(popup->isVisible() && embed->isEnabled());
    QCOMPARE(preview->property("text").toString(), "suffix:youtube.com\nip:192.0.2.0/24");
    QTest::mouseClick(popup, Qt::LeftButton, Qt::NoModifier, embedPoint);
    QTRY_VERIFY(!popup->isVisible());
    auto *name = editor->findChild<QObject *>("routingProfileName");
    auto *save = editor->findChild<QQuickItem *>("saveRouting");
    auto *apply = editor->findChild<QQuickItem *>("saveApplyRouting");
    auto *remove = editor->findChild<QObject *>("deleteRouting");
    auto *confirm = editor->findChild<QQuickWindow *>("deleteRoutingConfirmation");
    QVERIFY(name && save && apply && remove && confirm);
    QVERIFY(save->isEnabled() && apply->isEnabled());
    const auto copyName = name->property("text").toString();
    QVERIFY(!copyName.isEmpty() && copyName != "Custom route");
    const auto expected = "default direct\n[proxy]\nsrs:https://example.invalid/first.srs\n\n  # "
        + draft.section('\n', 3, 3).trimmed() + "\n  suffix:youtube.com\n  ip:192.0.2.0/24\n\nkeyword:later\n";
    QCOMPARE(rules->property("text").toString(), expected);
    QVERIFY(QMetaObject::invokeMethod(save, "clicked"));
    QTRY_COMPARE(backend.state().value("rules").toList().size(), 2);
    const auto saved = backend.state().value("rules").toList();
    QCOMPARE(saved.first().toMap().value("text").toString(), "default direct\n");
    QCOMPARE(saved.last().toMap().value("text").toString(), expected);
    QCOMPARE(saved.last().toMap().value("name").toString(), copyName);
    QCOMPARE(desktop.appliedPolicy(), "custom");
    // Embed the remaining adjacent link into the saved copy. Reuse the
    // separator, keep its name and apply only on explicit confirmation.
    const auto copyId = saved.last().toMap().value("id").toString();
    QTRY_COMPARE(editor->property("routeId").toString(), copyId);
    QTest::mouseMove(editor, rules->mapToScene(first.center()).toPoint());
    QTRY_VERIFY(popup->isExposed() && embed->isEnabled());
    QCOMPARE(preview->property("text").toString(), "domain:first.invalid");
    QVERIFY(QMetaObject::invokeMethod(embed, "clicked"));
    auto detached = expected;
    detached.replace("\nsrs:https://example.invalid/first.srs",
                     "\n\n# srs:https://example.invalid/first.srs\ndomain:first.invalid");
    QCOMPARE(rules->property("text").toString(), detached);
    QCOMPARE(name->property("text").toString(), copyName);
    QVERIFY(!refresh->isVisible());
    QVERIFY(apply->isEnabled() && QMetaObject::invokeMethod(apply, "clicked"));
    QTRY_COMPARE(desktop.appliedPolicy(), copyId);
    QTRY_VERIFY(!editor->isVisible());
    QTRY_COMPARE(backend.state().value("rules").toList().last().toMap().value("text").toString(), detached);
    evaluate(editor, "edit(); choose(0)");
    QTRY_COMPARE(QGuiApplication::focusWindow(), editor);
    backend.request("remove_routing", {{"route", copyId}});
    backend.request("apply_routing", {{"route", "proxy_all"}});
    QTRY_COMPARE(desktop.appliedPolicy(), "proxy_all");
    name->setProperty("text", "  CUSTOM route ");
    QTRY_VERIFY(!save->property("enabled").toBool());
    QVERIFY(!remove->property("visible").toBool());
    evaluate(editor, "choose(1)");
    QVERIFY(!remove->property("visible").toBool());
    evaluate(editor, "choose(choices.findIndex(item => item.id === 'custom'))");
    QTRY_VERIFY(save->property("enabled").toBool());
    QTRY_VERIFY(remove->property("visible").toBool());
    const auto draftBeforeBlur = rules->property("text").toString() + "\n# unsaved draft";
    QVERIFY(rules->setProperty("text", draftBeforeBlur));
    QVERIFY(QMetaObject::invokeMethod(remove, "clicked"));
    QTRY_COMPARE(QGuiApplication::focusWindow(), confirm);
    QCOMPARE(confirm->transientParent(), editor);
    // Moving to a different window dismisses the prompt and keeps the editor draft.
    QWindow other;
    other.resize(180, 120);
    other.show();
    other.requestActivate();
    QTRY_COMPARE(QGuiApplication::focusWindow(), &other);
    QTRY_VERIFY(!confirm->isVisible());
    QVERIFY(editor->isVisible());
    QCOMPARE(rules->property("text").toString(), draftBeforeBlur);
    other.close();
    editor->requestActivate();
    QTRY_COMPARE(QGuiApplication::focusWindow(), editor);
    QCOMPARE(editor->property("routeId").toString(), "custom");
    QVERIFY(QMetaObject::invokeMethod(remove, "clicked"));
    QTRY_COMPARE(QGuiApplication::focusWindow(), confirm);
    auto *confirmButton = confirm->findChild<QObject *>("confirmDeleteRouting");
    QVERIFY(confirmButton && QMetaObject::invokeMethod(confirmButton, "clicked"));
    QTRY_COMPARE(QGuiApplication::focusWindow(), editor);
    QVERIFY(!confirm->isVisible());
    QTRY_VERIFY(backend.state().value("rules").toList().isEmpty());
    QTRY_COMPARE(editor->property("routeId").toString(), QString());
    name->setProperty("text", "Custom route");
    QTRY_VERIFY(save->property("enabled").toBool());

    QTest::keyClick(editor, Qt::Key_Escape);
    QTRY_VERIFY(!editor->isVisible());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    backend.shutdown(false);
    QTRY_VERIFY(!backend.ready());
}

void GuiTest::connectionModes()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    QVERIFY(!engine.rootObjects().isEmpty());
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
    auto *proxy = window->findChild<QQuickItem *>("proxyMode");
    auto *tun = window->findChild<QQuickItem *>("tunMode");
    auto *button = window->findChild<QQuickItem *>("connectionButton");
    auto *view = window->findChild<QObject *>("profiles");
    QVERIFY(proxy && tun && button && view);
    backend.start();
    QTRY_VERIFY(profiles.rowCount() > 0);
    QVERIFY(QTest::qWaitForWindowActive(window));
    auto click = [&](QQuickItem *item) {
        const auto center = item->mapToScene(QPointF(item->width() / 2, item->height() / 2));
        QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, center.toPoint());
    };
    auto phase = [&] { return backend.connection().value("phase").toString(); };
    auto modes = [&] { return backend.connection().value("intent").toMap().value("modes").toMap(); };
    auto stopShortcut = [&] { QTest::keyClick(window, Qt::Key_S, Qt::ControlModifier); };
    QSignalSpy replies(&backend, &Backend::reply);
    auto backendProcessedInput = [&] {
        const auto id = backend.request("test_counters");
        return QTest::qWaitFor([&] {
            return std::any_of(replies.cbegin(), replies.cend(), [id](const auto &reply) {
                return reply.at(0).toInt() == id;
            });
        });
    };

    evaluate(view, "restoreSelection('p1')");
    QCOMPARE(window->property("selectedProfile").toString(), "p1");
    QVERIFY(!proxy->property("checked").toBool());
    QVERIFY(!tun->property("checked").toBool());
    QCOMPARE(button->property("text").toString(), "Connect");
    QVERIFY(!button->isEnabled());
    evaluate(window, "activate('p1')");
    QCOMPARE(window->property("problem").toString(), "Enable Proxy or TUN before connecting.");
    QCOMPARE(phase(), "disconnected");

    click(proxy);
    QTRY_VERIFY(modes().value("proxy").toBool());
    QVERIFY(!tun->property("checked").toBool());
    QCOMPARE(phase(), "disconnected");
    QTRY_VERIFY(button->isEnabled());
    click(tun);
    QTRY_VERIFY(modes().value("tun").toBool());
    QVERIFY(proxy->property("checked").toBool());
    QCOMPARE(phase(), "disconnected");
    stopShortcut();
    QVERIFY(backendProcessedInput());
    QCOMPARE(phase(), "disconnected");

    backend.request("test_hold_start");
    click(button);
    QTRY_COMPARE(phase(), "starting");
    QCOMPARE(button->property("text").toString(), "Disconnect");
    QVERIFY(button->isEnabled());
    stopShortcut();
    QTRY_COMPARE(phase(), "disconnected");
    QCOMPARE(button->property("text").toString(), "Connect");

    click(button);
    QTRY_COMPARE(phase(), "starting");
    backend.request("test_started");
    QTRY_COMPARE(desktop.marker(), "checking");
    QCOMPARE(button->property("text").toString(), "Disconnect");
    QCOMPARE(backend.proxy(), "127.0.0.1:10808");
    click(proxy);
    QTRY_VERIFY(backend.proxy().isEmpty());
    QVERIFY(tun->property("checked").toBool());
    QCOMPARE(phase(), "active");

    evaluate(view, "showFilters()");
    QTRY_VERIFY(window->activeFocusItem() && window->activeFocusItem()->objectName() == "columnFilter3");
    stopShortcut();
    QVERIFY(backendProcessedInput());
    QCOMPARE(phase(), "active");
    evaluate(view, "hideFilters()");

    evaluate(window, "editSettings()");
    QTRY_VERIFY(evaluate(window, "advanced.visible").toBool());
    stopShortcut();
    QVERIFY(backendProcessedInput());
    QCOMPARE(phase(), "active");
    evaluate(window, "advanced.close()");
    QTRY_VERIFY(!evaluate(window, "advanced.visible").toBool());

    backend.request("test_recovering");
    QTRY_COMPARE(phase(), "recovering");
    QVERIFY(button->isEnabled());
    QCOMPARE(button->property("text").toString(), "Disconnect");
    stopShortcut();
    QTRY_COMPARE(phase(), "disconnected");
    QVERIFY(!backend.connection().value("intent").toMap().value("requested").toBool());
    QCOMPARE(button->property("text").toString(), "Connect");
    QVERIFY(button->isEnabled());
    click(tun);
    QTRY_VERIFY(!button->isEnabled());
    QVERIFY(!proxy->property("checked").toBool());
    QVERIFY(!tun->property("checked").toBool());

    backend.request("test_restore_modes");
    QTRY_VERIFY(proxy->property("checked").toBool() && tun->property("checked").toBool());
    QCOMPARE(phase(), "disconnected");
    QVERIFY(button->isEnabled());
    click(button);
    QTRY_COMPARE(phase(), "starting");
    backend.request("test_waiting_for_network");
    QTRY_COMPARE(desktop.marker(), "verification_failed");
    QCOMPARE(desktop.healthTip(), "Waiting for network");
    backend.request("test_started");
    QTRY_COMPARE(desktop.marker(), "checking");
    backend.request("test_verified");
    QTRY_COMPARE(desktop.marker(), "connected");

    window->hide();
    QTRY_VERIFY(!backend.foreground());
    backend.request("test_waiting_for_network", {{"report_failure", true}});
    QTRY_COMPARE(desktop.marker(), "verification_failed");
    QVERIFY(backend.connection().value("active").toMap().isEmpty());
    window->show();
    auto *table = window->findChild<QObject *>("table");
    QVERIFY(table);
    const auto row = [&](const QString &id) {
        return qvariant_cast<QQuickItem *>(evaluate(table, QString("itemAtIndex(%1)").arg(profiles.indexOf(id))));
    };
    QTRY_VERIFY(row("p1") && row("p2"));
    QTRY_COMPARE(row("p1")->property("health").toString(), "verification_failed");
    QVERIFY(row("p1")->property("hasTint").toBool());
    QVERIFY(evaluate(row("p1"), "Accessible.description").toString().contains("Host network unavailable"));
    QVERIFY(row("p2")->property("health").toString().isEmpty());
    QCOMPARE(button->property("text").toString(), "Disconnect");
    stopShortcut();
    QTRY_COMPARE(phase(), "disconnected");
    QVERIFY(desktop.marker().isEmpty());
    QTRY_VERIFY(row("p1")->property("health").toString().isEmpty());
}

void GuiTest::essentialPaths()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    QVERIFY(!engine.rootObjects().isEmpty());
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
    auto *view = window->findChild<QObject *>("profiles");
    auto *table = window->findChild<QQuickItem *>("table");
    auto *sidebar = window->findChild<QQuickItem *>("sidebar");
    auto *menu = window->findChild<QObject *>("rowMenu");
    auto *operations = window->findChild<QObject *>("operations");
    auto *confirmation = window->findChild<QQuickWindow *>("confirmation");
    auto *drawer = window->findChild<QQuickItem *>("connectionDrawer");
    auto *connectionRows = window->findChild<QObject *>("connectionRows");
    auto *coreRows = window->findChild<QObject *>("coreLogRows");
    auto *coreLevel = window->findChild<QObject *>("coreLogLevel");
    QVERIFY(view && table && sidebar && menu && operations && confirmation);
    QVERIFY(drawer && connectionRows && coreRows && coreLevel);
    backend.start();
    QTRY_COMPARE(profiles.rowCount(), 2500);
    QVERIFY(QTest::qWaitForWindowExposed(window));
    QTRY_VERIFY(table->height() > 200);
    QCOMPARE(profiles.keyAt(1), "p1");
    auto cells = [&](const QString &id) {
        return profiles.data(profiles.index(profiles.indexOf(id)), Qt::UserRole + 5).toList();
    };
    QCOMPARE(cells("p1").at(6).toString(), "1.5");
    QVERIFY(!view->property("filtersVisible").toBool());
    QVERIFY(QTest::qWaitForWindowActive(window));
    // Let ListView finish incubating its initial buffer before resetting its model.
    QTest::qWait(100);
    evaluate(view, "focusTable()");
    const qreal firstOffset = table->property("contentY").toReal();
    wheel(window, table, QPoint(0, -13), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(table->property("contentY").toReal(), firstOffset + 39);
    wheel(window, table, QPoint(0, -41), QPoint(), Qt::ScrollMomentum);
    QTest::qWait(100);
    QCOMPARE(table->property("contentY").toReal(), firstOffset + 39);
    wheel(window, table, QPoint(), QPoint(0, -120), Qt::NoScrollPhase);
    const qreal wheelOffset = firstOffset + 39 + 3 * QApplication::wheelScrollLines()
                              * evaluate(view, "rowHeight").toReal();
    QCOMPARE(table->property("contentY").toReal(), wheelOffset);
    QTest::qWait(100);
    QCOMPARE(table->property("contentY").toReal(), wheelOffset);

    window->setWidth(850);
    QTRY_VERIFY(table->property("contentWidth").toReal() - table->width() >= 33);
    wheel(window, table, QPoint(0, -11), QPoint(), Qt::ScrollUpdate, Qt::ShiftModifier);
    QCOMPARE(table->property("contentX").toReal(), 33);
    QCOMPARE(table->property("contentY").toReal(), wheelOffset);
    wheel(window, table, QPoint(-4000, 0), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(table->property("contentX").toReal(), table->property("contentWidth").toReal() - table->width());
    wheel(window, table, QPoint(4000, 4000), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(table->property("contentY").toReal(), table->property("originY").toReal());
    QCOMPARE(table->property("contentX").toReal(), table->property("originX").toReal());
    window->setWidth(1200);

    QTest::keyClick(window, Qt::Key_Slash);
    QVERIFY(!view->property("filtersVisible").toBool());
    QTest::keyClick(window, Qt::Key_F, Qt::ControlModifier);
    QTRY_VERIFY(view->property("filtersVisible").toBool());
    auto *filter = window->activeFocusItem();
    QVERIFY(filter);
    QCOMPARE(filter->objectName(), "columnFilter3");
    QCOMPARE(filter->property("text").toString(), "");
    QTest::keyClick(window, Qt::Key_Slash);
    QCOMPARE(filter->property("text").toString(), "/");
    QTRY_COMPARE(profiles.rowCount(), 0);
    QTest::keyClick(window, Qt::Key_Escape);
    QVERIFY(!view->property("filtersVisible").toBool());
    QCOMPARE(window->activeFocusItem(), table);
    QCOMPARE(profiles.rowCount(), 0);
    QTest::keyClick(window, Qt::Key_F, Qt::ControlModifier);
    QTRY_COMPARE(window->activeFocusItem(), filter);
    QCOMPARE(filter->property("text").toString(), "/");
    evaluate(view, "clearFilters()");
    QTRY_COMPARE(filter->property("text").toString(), "");
    QTRY_COMPARE(profiles.rowCount(), 2500);
    QTest::keyClick(window, Qt::Key_Escape);

    evaluate(window, "groupDialog.edit()");
    auto *groupWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "groupDialog"));
    QVERIFY(groupWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), groupWindow);
    QCOMPARE(groupWindow->transientParent(), window);
    QTest::keyClick(groupWindow, Qt::Key_F, Qt::ControlModifier);
    QTest::keyClick(groupWindow, Qt::Key_Slash);
    QCOMPARE(evaluate(window, "groupName.text").toString(), "/");
    backend.copy("clipboard");
    QTest::keyClick(groupWindow, Qt::Key_V, Qt::ControlModifier);
    QCOMPARE(evaluate(window, "groupName.text").toString(), "/clipboard");
    QVERIFY(!view->property("filtersVisible").toBool());
    QTest::keyClick(groupWindow, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "groupDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    auto *header = window->findChild<QQuickItem *>("headerStrip");
    QVERIFY(header);
    const int latencyX = evaluate(view, "widths.slice(0, 4).reduce((x, _, column) => x + cellWidth(column), 0)")
        .toInt() + 10;
    const auto latencyHeader = header->mapToScene(QPointF(latencyX, header->height() / 2)).toPoint();
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortColumn(), 4);
    QCOMPARE(profiles.sortDirection(), 1);
    QCOMPARE(profiles.keyAt(0), "p1");
    QCOMPARE(profiles.keyAt(1), "p3");
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortDirection(), -1);
    evaluate(window, "saveUi()");
    QTRY_COMPARE(backend.state().value("ui").toMap().value("sort_direction").toInt(), -1);
    QCOMPARE(backend.state().value("ui").toMap().value("sort_column").toInt(), 4);
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortDirection(), 0);
    evaluate(window, "saveUi()");
    QTRY_COMPARE(backend.state().value("ui").toMap().value("sort_column").toInt(), -1);
    QCOMPARE(backend.state().value("ui").toMap().value("sort_direction").toInt(), 0);
    QCOMPARE(cells("p1").at(4).toString(), "40.0 ms");
    QCOMPARE(cells("p1").at(5).toString(), "100.00 Mbps");
    profiles.filter(4, "40.0 ms");
    profiles.filter(5, "100.00 Mbps");
    QCOMPARE(profiles.matching(), QVariantList{"p1"});
    profiles.clearFilters();

    for (const int column : {7, 8}) {
        QVERIFY(cells("p0").at(column).toString().isEmpty());
        QCOMPARE(cells("p1").at(column).toString(), QLocale().formattedDataSize(column == 7 ? 10 : 50));
        profiles.filter(column, QLocale().formattedDataSize(0));
        QCOMPARE(profiles.keyAt(0), "p0");
        profiles.clearFilters();
        profiles.cycleSort(column);
        QCOMPARE(profiles.keyAt(0), "p0");
        QCOMPARE(profiles.keyAt(1), "p1");
        profiles.cycleSort(column);
        QCOMPARE(profiles.keyAt(profiles.rowCount() - 1), "p0");
        profiles.cycleSort(column);
    }

    evaluate(table, "positionViewAtBeginning()");
    QTest::qWait(50);
    const QPoint first = table->mapToScene(QPointF(120, 10)).toPoint();
    const QPoint second = table->mapToScene(QPointF(120, evaluate(view, "rowHeight").toInt() + 10)).toPoint();
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, first);
    QCOMPARE(view->property("currentId").toString(), "p0");
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, first);
    QTest::mousePress(window, Qt::LeftButton, Qt::ControlModifier, second);
    QCOMPARE(evaluate(view, "Object.keys(selected).join(',')").toString(), "p0,p1");
    QTest::mouseRelease(window, Qt::LeftButton, Qt::ControlModifier, second);
    QTest::mousePress(window, Qt::RightButton, Qt::NoModifier, first);
    QTRY_VERIFY(menu->property("opened").toBool());
    QTest::mouseRelease(window, Qt::RightButton, Qt::NoModifier, first);
    QCOMPARE(evaluate(window, "menuProfiles.join(',')").toString(), "p0,p1");
    evaluate(menu, "close()");
    QTRY_VERIFY(!menu->property("visible").toBool());

    profiles.setGrouped(true);
    profiles.filter(3, "Sample 1");
    evaluate(view, "groupClicked('a'); focusTable()");
    QTest::keyPress(window, Qt::Key_Control);
    const auto selectAll = [&] {
        QKeyEvent press(QEvent::KeyPress, Qt::Key_A, Qt::ControlModifier);
        QCoreApplication::sendEvent(window, &press);
        QKeyEvent release(QEvent::KeyRelease, Qt::Key_A, Qt::ControlModifier);
        QCoreApplication::sendEvent(window, &release);
    };
    selectAll();
    QTRY_COMPARE(evaluate(view, "Object.keys(selected).length").toInt(), profiles.matching("a").size());
    selectAll();
    QTRY_COMPARE(evaluate(view, "Object.keys(selected).length").toInt(), profiles.matching().size());
    QTest::keyRelease(window, Qt::Key_Control);
    QCOMPARE(view->property("groupSelectedAll").toBool(), false);
    profiles.filter(3, "");
    const int rowHeight = evaluate(sidebar, "itemAtIndex(0).height").toInt();
    QCOMPARE(sidebar->property("wheelStep").toReal(), rowHeight);
    evaluate(view, "clearGroupSelection()");
    const QPoint edge = sidebar->mapToScene(QPointF(30, rowHeight - 2)).toPoint();
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, edge);
    QCOMPARE(view->property("sidebarGroup").toString(), "a");
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, edge);
    QCOMPARE(view->property("sidebarGroup").toString(), "a");
    const QPoint start = sidebar->mapToScene(QPointF(30, rowHeight / 2.)).toPoint();
    const QPoint end = edge + QPoint(0, rowHeight);
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, start);
    QTest::mouseMove(window, start + QPoint(0, 15));
    QTest::mouseMove(window, end);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, end);
    QTRY_COMPARE_WITH_TIMEOUT(profiles.keyAt(0), "group:b", 2000);
    profiles.setGrouped(false);

    backend.copy("synthetic paste");
    evaluate(window, "paste('b')");
    QVERIFY(window->property("notice").toString().contains("manual group"));
    QVERIFY(window->property("problem").toString().isEmpty());
    evaluate(view, "groupClicked('a'); focusTable()");
    QCOMPARE(view->property("sidebarGroup").toString(), "a");
    QSignalSpy pasteReplies(&backend, &Backend::reply);
    QTest::keyClick(window, Qt::Key_V, Qt::ControlModifier);
    QTRY_VERIFY(std::any_of(pasteReplies.cbegin(), pasteReplies.cend(), [](const auto &reply) {
        return reply.at(1).toString() == "paste" && reply.at(2).toBool();
    }));
    evaluate(view, "focusTable()");
    QTest::keyClick(window, Qt::Key_Escape);
    QTRY_VERIFY(view->property("sidebarGroup").toString().isEmpty());

    backend.copy("https://example.invalid/subscription");
    QTest::keyClick(window, Qt::Key_V, Qt::ControlModifier);
    auto *subscriptionWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "subscriptionDialog"));
    QVERIFY(subscriptionWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), subscriptionWindow);
    QCOMPARE(subscriptionWindow->transientParent(), window);
    QCOMPARE(evaluate(window, "url.text").toString(),
             "https://example.invalid/subscription");
    QCOMPARE(evaluate(window, "subscriptionDialog.group").toString(), "");
    QTest::keyClick(subscriptionWindow, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "subscriptionDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    evaluate(view, "focusTable()");
    backend.copy("vless://synthetic");
    QTest::keyClick(window, Qt::Key_V, Qt::ControlModifier);
    auto *importWindow = qvariant_cast<QQuickWindow *>(evaluate(window, "clipboardDialog"));
    QVERIFY(importWindow);
    QTRY_COMPARE(QGuiApplication::focusWindow(), importWindow);
    QCOMPARE(importWindow->transientParent(), window);
    evaluate(window, "clipboardDialog.submit()");
    QTRY_VERIFY(!evaluate(window, "clipboardDialog.visible").toBool());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);

    auto *toolbar = window->findChild<QQuickItem *>("mainToolbar");
    auto *diagnostics = window->findChild<QQuickItem *>("diagnosticsButton");
    auto *verify = window->findChild<QQuickItem *>("verifyButton");
    auto *listener = window->findChild<QQuickItem *>("listenerAddress");
    auto *progress = window->findChild<QObject *>("operationProgress");
    QVERIFY(toolbar && diagnostics && verify && listener && progress);
    const auto toolbarHeight = toolbar->height();
    auto click = [&](QQuickItem *button) {
        QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, button->mapToScene(
            QPointF(button->width() / 2, button->height() / 2)).toPoint());
    };

    auto *sidebarSplitter = window->findChild<QQuickItem *>("sidebarSplitter");
    QVERIFY(sidebarSplitter);
    auto drag = [&](const QPoint &start, const QPoint &end) {
        QTest::mouseMove(window, start);
        QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, start);
        QTest::mouseMove(window, end);
        QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, end);
    };
    const auto sidebarWidth = sidebar->width();
    const QPoint sidebarGrab = sidebarSplitter->mapToScene(QPointF(2, 80)).toPoint();
    drag(sidebarGrab, sidebarGrab + QPoint(35, 0));
    QTRY_VERIFY(sidebar->width() > sidebarWidth + 20);
    const QPoint sidebarReset = sidebarSplitter->mapToScene(QPointF(sidebarSplitter->width() / 2, 80)).toPoint();
    drag(sidebarReset, sidebarReset - QPoint(qRound(sidebar->width() - sidebarWidth), 0));
    QTRY_COMPARE(sidebar->width(), sidebarWidth);

    click(diagnostics);
    auto *splitter = window->findChild<QQuickItem *>("diagnosticsSplitter");
    QVERIFY(splitter);
    QTRY_VERIFY(splitter->isVisible());
    QTRY_VERIFY(splitter->width() > 200 && splitter->y() > header->height());
    const auto splitterStart = [&] { return splitter->mapToScene(QPointF(splitter->width() / 2, 2)).toPoint(); };
    drag(splitterStart(), QPoint(splitterStart().x(), 25));
    QTRY_VERIFY(qAbs(drawer->height() - view->property("maximumDiagnosticsHeight").toReal()) <= 1);
    QVERIFY(table->height() >= evaluate(view, "3 * rowHeight").toReal() - 1);
    const auto chosenHeight = view->property("diagnosticsHeight").toInt();
    QVERIFY(chosenHeight > 0);
    click(diagnostics);
    QTRY_VERIFY(!splitter->isVisible());
    click(diagnostics);
    const int fullHeight = window->height();
    window->setHeight(420);
    QTRY_VERIFY(drawer->height() < chosenHeight);
    QCOMPARE(view->property("diagnosticsHeight").toInt(), chosenHeight);
    window->setHeight(fullHeight);
    QTRY_VERIFY(qAbs(drawer->height() - chosenHeight) <= 1);
    drag(splitterStart(), QPoint(splitterStart().x(), fullHeight - 4));
    QTRY_VERIFY(qAbs(drawer->height() - view->property("minimumDiagnosticsHeight").toReal()) <= 1);
    evaluate(window, "saveUi()");
    QTRY_COMPARE(backend.state().value("ui").toMap().value("diagnostics_height").toInt(),
                 view->property("diagnosticsHeight").toInt());
    click(diagnostics);
    evaluate(view, "diagnosticsHeight = 0");

    evaluate(table, "positionViewAtBeginning()");
    auto rowItem = [&](const QString &id) {
        return qvariant_cast<QQuickItem *>(evaluate(table, QString("itemAtIndex(%1)").arg(profiles.indexOf(id))));
    };
    QQuickItem *activeRow = nullptr;
    QTRY_VERIFY((activeRow = rowItem("p1")));
    auto surface = [&] { return activeRow->property("surface").value<QColor>(); };
    auto stripe = [&] { return activeRow->property("stripe").value<QColor>(); };
    const auto rowBackground = qvariant_cast<QQuickItem *>(activeRow->property("background"));
    QVERIFY(rowBackground);
    QTRY_COMPARE(rowBackground->width(), table->property("contentWidth").toReal());
    backend.request("connect", {{"profile", "p1"}, {"mode", "proxy"}});
    QTRY_COMPARE(desktop.marker(), "checking");
    QTRY_COMPARE(activeRow->property("health").toString(), "checking");
    const QColor checking = surface();
    QVERIFY(checking.red() > checking.blue() && checking.green() > checking.blue());
    QVERIFY(!verify->isEnabled());
    QVERIFY(evaluate(activeRow, "Accessible.description").toString().contains("Checking"));
    QCOMPARE(toolbar->height(), toolbarHeight);
    QTRY_COMPARE(cells("p1").at(2).toString(), "sing-box");
    // An unrelated user-facing error survives a failed check and its recovery.
    evaluate(window, "problem = 'Controlled unrelated operation error'");
    const auto unrelated = window->property("problem").toString();
    backend.request("test_verified");
    QTRY_COMPARE(desktop.marker(), "connected");
    QTRY_VERIFY(verify->isEnabled());
    evaluate(view, "choose([]); focusProfile('p0', 'b'); focusTable()");
    const QColor connected = surface();
    QVERIFY(connected.green() > connected.red() && connected.green() > connected.blue());
    QVERIFY(!activeRow->property("keyboardFocus").toBool());
    QTest::keyClick(window, Qt::Key_Down);
    QTRY_VERIFY(activeRow->property("keyboardFocus").toBool());
    const QColor selected = surface();
    QVERIFY(selected != connected && selected.green() > selected.red() && selected.green() > selected.blue());
    const QString contrast = "Colors.contrast(Colors.luminance(foreground), Colors.luminance(surface))";
    QVERIFY(evaluate(activeRow, contrast).toReal() >= 4.5);
    const auto originalPalette = QGuiApplication::palette();
    QPalette light = originalPalette;
    light.setColor(QPalette::Base, Qt::white);
    light.setColor(QPalette::AlternateBase, QColor("#f2f2f2"));
    light.setColor(QPalette::Text, Qt::black);
    QGuiApplication::setPalette(light);
    QTRY_VERIFY(stripe().lightness() > 200);
    QVERIFY(evaluate(activeRow, contrast).toReal() >= 4.5);
    QVERIFY(surface().green() > surface().red() && surface().green() > surface().blue());
    QGuiApplication::setPalette(originalPalette);
    QTRY_COMPARE(surface(), selected);

    backend.request("test_rechecking");
    QTRY_VERIFY(!verify->isEnabled());
    QCOMPARE(surface(), selected);
    backend.request("test_profile_failure");
    QTRY_COMPARE(activeRow->property("health").toString(), "verification_failed");
    QVERIFY(surface().red() > surface().green() && surface().red() > surface().blue());
    QVERIFY(evaluate(activeRow, "Accessible.description").toString().contains("Controlled profile GET timeout"));

    evaluate(view, "choose([])");
    QTRY_VERIFY(verify->isEnabled());
    click(verify);
    QTRY_COMPARE(desktop.marker(), "unavailable");
    QVERIFY(!activeRow->property("hasTint").toBool());
    if (!activeRow->property("hovered").toBool())
        QCOMPARE(surface(), stripe());
    QTRY_VERIFY(evaluate(operations, "!!finished[20]").toBool());
    QVERIFY(desktop.healthTip().contains("Controlled service unavailable"));
    QCOMPARE(window->property("problem").toString(), unrelated);
    backend.request("test_verified");
    QTRY_COMPARE(desktop.marker(), "connected");
    QVERIFY(!drawer->property("visible").toBool());
    click(diagnostics);
    QTRY_COMPARE(connectionRows->property("count").toInt(), 2);
    QVERIFY(!drawer->findChild<QQuickItem *>("connectionStatus"));
    QVERIFY(evaluate(diagnostics, "ToolTip.text").toString().contains("Connected"));
    QCOMPARE(listener->property("text").toString(), "127.0.0.1:10808");
    auto *proxyStats = drawer->findChild<QObject *>("proxySessionStats");
    QVERIFY(proxyStats);
    QCOMPARE(proxyStats->property("address").toString(), "192.0.2.1");
    QCOMPARE(toolbar->height(), toolbarHeight);
    QCOMPARE(evaluate(drawer, "sample.connections[0].destination").toString(), "example.invalid:443");
    QCOMPARE(evaluate(drawer, "sample.proxy.rx").toInt(), 25600);
    QVERIFY(evaluate(drawer, "sample.host === undefined").toBool());
    backend.request("test_more_connections");
    QTRY_COMPARE(connectionRows->property("count").toInt(), 34);
    auto *connectionsList = qobject_cast<QQuickItem *>(connectionRows);
    QVERIFY(connectionsList);
    QTRY_VERIFY(evaluate(connectionRows, "height > 0 && contentHeight >= height + 13").toBool());
    const qreal connectionY = connectionRows->property("contentY").toReal();
    wheel(window, connectionsList, QPoint(0, -13), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(connectionRows->property("contentY").toReal(), connectionY + 13);
    wheel(window, connectionsList, QPoint(0, -41), QPoint(), Qt::ScrollMomentum);
    QCOMPARE(connectionRows->property("contentY").toReal(), connectionY + 13);

    QCOMPARE(backend.coreLog()->rowCount(), 0);
    drawer->setProperty("currentTab", 1);
    QTRY_COMPARE(backend.coreLog()->rowCount(), 2);
    QTRY_COMPARE(backend.coreMissed(), 2);
    QTRY_COMPARE(backend.coreDropped(), 3);
    QCOMPARE(coreLevel->property("currentIndex").toInt(), 1);
    QCOMPARE(coreRows->property("count").toInt(), 0);
    auto *warningLevel = qvariant_cast<QQuickItem *>(evaluate(coreLevel, "levels.itemAt(2)"));
    QVERIFY(warningLevel);
    click(warningLevel);
    QCOMPARE(coreLevel->property("currentIndex").toInt(), 2);
    QVERIFY(warningLevel->property("checked").toBool());
    QTRY_COMPARE(coreRows->property("count").toInt(), 1);
    warningLevel->forceActiveFocus();
    QTest::keyClick(window, Qt::Key_Left);
    QCOMPARE(coreLevel->property("currentIndex").toInt(), 1);
    QTest::keyClick(window, Qt::Key_Left);
    QCOMPARE(coreLevel->property("currentIndex").toInt(), 0);
    QTRY_COMPARE(coreRows->property("count").toInt(), 2);
    auto *item = qvariant_cast<QQuickItem *>(evaluate(coreRows, "itemAtIndex(0)"));
    QTRY_VERIFY((item = qvariant_cast<QQuickItem *>(evaluate(coreRows, "itemAtIndex(0)"))));
    auto *severity = item->findChild<QObject *>("logSeverity");
    auto *message = item->findChild<QObject *>("logMessage");
    QVERIFY(severity && message);
    QCOMPARE(severity->property("text").toString(), "Warning");
    QCOMPARE(message->property("text").toString(), "<b>connection refused</b>");
    QVERIFY(evaluate(message, "textFormat === Text.PlainText").toBool());
    QVERIFY(severity->property("color").value<QColor>() != message->property("color").value<QColor>());
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier,
                      item->mapToScene(QPointF(8, item->height() / 2)).toPoint());
    QTest::keyClick(window, Qt::Key_C, Qt::ControlModifier);
    QTRY_VERIFY(backend.clipboard().contains("<b>connection refused</b>"));

    QSignalSpy subscriptions(&backend, &Backend::reply);
    drawer->setProperty("currentTab", 2);
    QTRY_VERIFY(std::any_of(subscriptions.cbegin(), subscriptions.cend(), [](const auto &reply) {
        return reply.at(1).toString() == "subscribe_core_logs";
    }));
    QCOMPARE(backend.coreLog()->rowCount(), 0);
    auto *applicationLog = qobject_cast<LogModel *>(backend.applicationLog());
    QVERIFY(applicationLog);
    QStringList appMessages;
    for (int i = 0; i < applicationLog->rowCount(); ++i)
        appMessages.append(applicationLog->index(i, 0).data(Qt::UserRole).toMap().value("message").toString());
    const QString activity = appMessages.join('\n');
    QVERIFY(activity.contains("Checking connectivity"));
    QVERIFY(!activity.contains("Requested:") && !activity.contains("Accepted:"));
    int rejectionWarnings = 0;
    qint64 rejectionKey = 0;
    for (int i = 0; i < applicationLog->rowCount(); ++i) {
        const auto entry = applicationLog->index(i, 0).data(Qt::UserRole).toMap();
        if (entry.value("severity").toString() == "warn"
                && entry.value("message").toString().contains("Incompatible entries skipped: 1")) {
            ++rejectionWarnings;
            rejectionKey = applicationLog->keyAt(i);
        }
    }
    QCOMPARE(rejectionWarnings, 1);
    auto *applicationLevel = window->findChild<QObject *>("applicationLogLevel");
    auto *applicationRows = window->findChild<QQuickItem *>("applicationLogRows");
    QVERIFY(applicationLevel && applicationRows);
    applicationLevel->setProperty("currentIndex", 2);
    const int rejectionRow = applicationLog->filtered()->indexOf(rejectionKey);
    QVERIFY(rejectionRow >= 0);
    evaluate(applicationRows, QString("positionViewAtIndex(%1, ListView.Contain)").arg(rejectionRow));
    QQuickItem *rejectionItem = nullptr;
    const QString rejectionLookup = QString("itemAtIndex(%1)").arg(rejectionRow);
    QTRY_VERIFY((rejectionItem = qvariant_cast<QQuickItem *>(evaluate(applicationRows, rejectionLookup))));
    auto *copyDebug = rejectionItem->findChild<QQuickItem *>("copyLogDebugInfo");
    QVERIFY(copyDebug && copyDebug->isVisible());
    click(copyDebug);
    QCOMPARE(backend.clipboard(), "Incompatible entries skipped: 1\nEntry 2: vless://example.invalid:443\n  Unsupported option");
    applicationLevel->setProperty("currentIndex", 1);
    QVERIFY(activity.contains("Connected"));
    QVERIFY(!activity.contains("vless://synthetic") && !activity.contains("https://example.invalid/subscription"));

    drawer->setProperty("currentTab", 1);
    QTRY_COMPARE(backend.coreLog()->rowCount(), 3);
    const auto late = backend.coreLog()->index(2, 0).data(Qt::UserRole).toMap();
    QCOMPARE(late.value("instance").toString(), "88336611-test");
    QCOMPARE(late.value("source").toString(), "test");
    QCOMPARE(backend.coreDropped(), 3);

    backend.request("test_core_burst");
    QTRY_COMPARE(backend.coreLog()->rowCount(), 511);
    QVERIFY(backend.coreLog()->property("evicted").toInt() > 0);
    const auto tail = backend.coreLog()->index(510, 0).data(Qt::UserRole).toMap();
    QCOMPARE(tail.value("sequence").toInt(), 547);
    auto *logContent = qvariant_cast<QQuickItem *>(coreRows->property("contentItem"));
    QVERIFY(logContent && logContent->childItems().size() < 100);
    QTRY_VERIFY(coreRows->property("atYEnd").toBool());
    evaluate(coreRows, "positionViewAtIndex(200, ListView.Beginning)");
    auto *logList = qobject_cast<QQuickItem *>(coreRows);
    QVERIFY(logList);
    const qreal logY = coreRows->property("contentY").toReal();
    wheel(window, logList, QPoint(0, -13), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(coreRows->property("contentY").toReal(), logY + 19.5);
    wheel(window, logList, QPoint(0, -41), QPoint(), Qt::ScrollMomentum);
    QTest::qWait(100);
    QCOMPARE(coreRows->property("contentY").toReal(), logY + 19.5);
    const int anchor = evaluate(coreRows, "indexAt(1, contentY + 1)").toInt();
    QVERIFY(anchor > 100 && anchor < 300);
    evaluate(view, "trafficOpen = false");
    QTRY_COMPARE(connectionRows->property("count").toInt(), 0);
    QTRY_COMPARE(backend.coreLog()->rowCount(), 0);
    evaluate(view, "trafficOpen = true");
    QTRY_COMPARE(backend.coreLog()->rowCount(), 511);
    QTRY_COMPARE(evaluate(coreRows, "indexAt(1, contentY + 1)").toInt(), anchor);
    evaluate(view, "trafficOpen = false");
    QVERIFY(!desktop.healthTip().contains("Controlled service unavailable"));
    QCOMPARE(window->property("problem").toString(), unrelated);

    profiles.setGrouped(true);
    profiles.cycleSort(5);
    evaluate(window, "menuProfiles = ['p1', 'p2']; requestScan(true)");
    auto *scan = window->findChild<QObject *>("speedtestPage");
    QVERIFY(scan);
    QTRY_COMPARE(scan->property("operation").toInt(), 25);
    auto *limits = scan->findChild<QObject *>("speedtestLimits");
    QVERIFY(limits);
    QTRY_VERIFY(limits->property("text").toString().contains("1250 ms"));
    QCOMPARE(cells("p1").at(5).toString(), "100.00 Mbps");
    QTRY_VERIFY(cells("p2").at(5).toString().startsWith("~"));
    QCOMPARE(profiles.keyAt(profiles.groupIndex("b") + 1), "p2");
    QVERIFY(drawer->property("visible").toBool());
    QCOMPARE(drawer->property("currentTab").toInt(), 3);
    QCOMPARE(diagnostics->property("running").toInt(), 1);
    QCOMPARE(toolbar->height(), toolbarHeight);
    const int fullWidth = window->width();
    evaluate(view, "showFilters(); editFilter(3, 'Sample')");
    for (const int width : {660, 760, 1000}) {
        window->setWidth(width);
        QTRY_VERIFY(evaluate(toolbar, "contentItem.children.filter(item => item.visible)"
                                     ".every(item => item.x + item.width <= contentItem.width + 1)").toBool());
    }
    window->setWidth(fullWidth);
    evaluate(view, "hideFilters(); clearFilters()");
    backend.request("test_confirm_rank");
    QTRY_COMPARE(cells("p2").at(6).toString(), "1");
    QCOMPARE(cells("p1").at(6).toString(), "2.5");
    auto *cancel = scan->findChild<QQuickItem *>("cancelSpeedtest");
    QVERIFY(cancel && cancel->isVisible());
    click(cancel);
    QTRY_VERIFY(!drawer->property("visible").toBool());
    QCOMPARE(drawer->property("currentTab").toInt(), 1);
    QCOMPARE(toolbar->height(), toolbarHeight);
    QTRY_VERIFY(cells("p2").at(5).toString().isEmpty());
    QCOMPARE(cells("p1").at(6).toString(), "1.5");
    QCOMPARE(profiles.keyAt(profiles.groupIndex("b") + 1), "p0");
    profiles.setGrouped(false);
    backend.request("test_scan_failure");
    QTRY_VERIFY(window->property("problem").toString().contains("VPN core is missing"));
    QVERIFY(cells("p2").at(5).toString().isEmpty());
    QCOMPARE(cells("p1").at(5).toString(), "100.00 Mbps");
    drawer->setProperty("currentTab", 2);
    evaluate(view, "trafficOpen = true");
    QTRY_VERIFY([&] {
        for (int i = 0; i < backend.applicationLog()->rowCount(); ++i) {
            const auto entry = backend.applicationLog()->index(i, 0).data(Qt::UserRole).toMap();
            if (entry.value("message").toString().contains("0 of 2 profiles attempted · 0 confirmed"))
                return true;
        }
        return false;
    }());
    evaluate(view, "trafficOpen = false");

    evaluate(window, "editSettings()");
    auto *advanced = window->findChild<QQuickWindow *>("advanced");
    QVERIFY(advanced);
    QTRY_VERIFY(advanced->isVisible());
    auto *settingsTabs = advanced->findChild<QObject *>("settingsTabs");
    QVERIFY(settingsTabs);
    settingsTabs->setProperty("currentIndex", 1);
    evaluate(advanced, "update('probes', draft.probes.concat(["
                       "{url: 'https://ip.example.invalid/', expect: {type: 'json_ip', value: 'ip'}}]))");
    auto *probeEditors = advanced->findChild<QObject *>("probeEditors");
    QVERIFY(probeEditors);
    QQuickItem *probe = nullptr;
    QTRY_VERIFY((probe = qvariant_cast<QQuickItem *>(evaluate(probeEditors, "itemAt(1)"))));
    auto *expectation = probe->findChild<QObject *>("probeExpectation");
    QVERIFY(expectation);
    QTRY_COMPARE(expectation->property("currentText").toString(), "JSON IP field");
    evaluate(advanced, "updateProbe(1, {expect: {type: 'ip'}})");
    QCOMPARE(expectation->property("currentText").toString(), "Plain IP address");
    settingsTabs->setProperty("currentIndex", 0);
    evaluate(advanced, "updateProbe(1, null); update('preferred_core', 'sing_box'); apply(draft)");
    QTRY_VERIFY(!advanced->isVisible());
    QTRY_COMPARE(backend.state().value("settings").toMap().value("preferred_core").toString(), "sing_box");

    evaluate(window, "editRouting()");
    auto *editor = window->findChild<QQuickWindow *>("routingEditor");
    QVERIFY(editor);
    evaluate(editor, "choose(3)");
    auto *invalidDraft = editor->findChild<QQuickItem *>("routingRules");
    QVERIFY(invalidDraft);
    invalidDraft->setProperty("text", "default direct\ninvalid");
    evaluate(editor, "save(false)");
    QTRY_VERIFY(editor->property("feedback").toString().contains("Line 2"));
    evaluate(editor, "close()");
    backend.request("preview_import", {{"path", "/tmp/mock.minip"}});
    QTRY_COMPARE(QGuiApplication::focusWindow(), confirmation);
    QTest::keyClick(confirmation, Qt::Key_Return);
    QTRY_VERIFY(profiles.grouped());
    QCOMPARE(profiles.sortColumn(), 6);
    QCOMPARE(profiles.sortDirection(), -1);

    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
    QVERIFY(desktop.marker().isEmpty());
}

void GuiTest::connectionTests()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *menu = window->findChild<QObject *>("rowMenu");
    QVERIFY(menu);
    auto *scan = window->findChild<QObject *>("speedtestPage");
    auto *phase = scan ? scan->findChild<QObject *>("speedtestPhase") : nullptr;
    QVERIFY(phase);
    const auto phaseText = [phase] { return phase->property("text").toString(); };
    QCOMPARE(phaseText(), "No speedtest is running.");
    scan->setProperty("pendingRequest", 42);
    QCOMPARE(phaseText(), "Preparing speedtest…");
    evaluate(scan, "cancel()");
    QCOMPARE(phaseText(), "Cancelling speedtest…");
    evaluate(scan, "lost()");
    scan->setProperty("operation", 42);
    QCOMPARE(phaseText(), "Preparing speedtest…");
    evaluate(scan, "lost()");
    QCOMPARE(phaseText(), "No speedtest is running.");
    backend.start();
    QTRY_VERIFY(profiles.indexOf("p2") >= 0);
    const auto cells = [&](const QString &id) {
        return profiles.data(profiles.index(profiles.indexOf(id)), Qt::UserRole + 5).toList();
    };
    evaluate(window, "menuProfiles = ['p1', 'p2']");
    QCOMPARE(evaluate(menu, "itemAt(1).text").toString(), "Connection Test");
    QCOMPARE(evaluate(menu, "itemAt(2).text").toString(), "Deadline Connection Test");
    QCOMPARE(evaluate(menu, "itemAt(3).text").toString(), "Speedtest");
    QCOMPARE(evaluate(menu, "itemAt(4).text").toString(), "Deadline Speedtest");
    evaluate(menu, "itemAt(1).triggered()");
    QTRY_COMPARE(cells("p2").at(4).toString(), "12.3 ms");
    evaluate(menu, "itemAt(2).triggered()");
    QTRY_COMPARE(cells("p2").at(4).toString(), "23.5 ms");
    QVERIFY(cells("p2").at(5).toString().isEmpty());
    QCOMPARE(cells("p1").at(6).toString(), "1.5");
    evaluate(window, "menuProfiles = ['p1', 'p2']");
    auto *copyProfileUrl = menu->findChild<QObject *>("copyProfileUrl");
    QVERIFY(copyProfileUrl);
    QCOMPARE(copyProfileUrl->property("text").toString(), "Copy profile URL");
    evaluate(window, "menuProfile = 'p0'; rowMenu.open()");
    QTRY_VERIFY(menu->property("opened").toBool());
    QVERIFY(!copyProfileUrl->property("enabled").toBool());
    evaluate(menu, "close()");
    evaluate(window, "menuProfile = 'p2'; rowMenu.open()");
    QTRY_VERIFY(menu->property("opened").toBool());
    QVERIFY(copyProfileUrl->property("enabled").toBool());
    evaluate(copyProfileUrl, "triggered()");
    QTRY_COMPARE(backend.clipboard(), "vless://synthetic-p2@example.invalid:443");
    evaluate(menu, "close()");
    auto *clearStats = menu->findChild<QObject *>("clearStats");
    QVERIFY(clearStats);
    QCOMPARE(clearStats->property("text").toString(), "Clear Stats");
    evaluate(clearStats, "triggered()");
    QTRY_VERIFY(cells("p1").at(6).toString().isEmpty());
    QTRY_VERIFY(cells("p2").at(4).toString().isEmpty());
    for (const auto &id : {"p1", "p2"}) {
        QVERIFY(cells(id).at(5).toString().isEmpty());
        QVERIFY(cells(id).at(7).toString().isEmpty());
        QVERIFY(cells(id).at(8).toString().isEmpty());
    }
    QVERIFY(!cells("p3").at(6).toString().isEmpty());
    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
}

void GuiTest::incompatibleBackend()
{
    Backend backend;
    QSignalSpy unavailable(&backend, &Backend::unavailable);
    qputenv("MINIP_TEST_LEGACY", "1");
    backend.start();
    qunsetenv("MINIP_TEST_LEGACY");
    QTRY_VERIFY(!unavailable.isEmpty());
    QVERIFY(unavailable.first().first().toString().contains("incompatible"));
    QVERIFY(!backend.ready());
}

void GuiTest::stdoutClosure()
{
    Backend backend;
    backend.start();
    QTRY_VERIFY(backend.ready());
    QCOMPARE(backend.coreLog()->rowCount(), 0);
    QCOMPARE(backend.coreMissed(), 0);
    backend.setCoreLogsEnabled(true);
    QTRY_COMPARE(backend.coreLog()->rowCount(), 2);
    backend.request("test_eof");
    QTRY_VERIFY_WITH_TIMEOUT(!backend.ready(), 500);
}

void GuiTest::groupSelection()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *view = window->findChild<QObject *>("profiles");
    auto *sidebar = window->findChild<QQuickItem *>("sidebar");
    auto *dialog = window->findChild<QQuickWindow *>("removeSubscription");
    QVERIFY(view && sidebar && dialog);
    QVERIFY(!window->findChild<QQuickWindow *>("subscriptionSources"));
    backend.start();
    QTRY_COMPARE(sidebar->property("count").toInt(), 2);
    QVERIFY(QTest::qWaitForWindowActive(window));
    const QPoint blank = sidebar->mapToScene(QPointF(35, sidebar->height() - 15)).toPoint();
    QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, blank);
    QTRY_VERIFY(evaluate(window, "groupMenu.opened").toBool());
    QVERIFY(window->property("menuGroup").toString().isEmpty());
    evaluate(window, "groupMenu.close()");
    QTRY_VERIFY(!evaluate(window, "groupMenu.visible").toBool());
    backend.request("test_more_groups");
    QTRY_COMPARE(sidebar->property("count").toInt(), 52);
    const int height = view->property("rowHeight").toInt();
    auto click = [&](int row, Qt::KeyboardModifiers modifiers = Qt::NoModifier,
                     Qt::MouseButton button = Qt::LeftButton) {
        const auto point = sidebar->mapToScene(QPointF(35, row * height + height / 2.)).toPoint();
        QTest::mouseClick(window, button, modifiers, point);
    };
    auto selected = [&]() { return evaluate(view, "sidebarIds.join(',')").toString(); };
    evaluate(view, "restoreSelection('p1')");
    click(3);
    click(1, Qt::ControlModifier);
    QCOMPARE(selected(), "g1,b");
    click(1, Qt::ControlModifier);
    QCOMPARE(selected(), "g1");
    click(3, Qt::ShiftModifier);
    QCOMPARE(selected(), "b,g0,g1");
    QTest::keyClick(window, Qt::Key_A, Qt::ControlModifier);
    QCOMPARE(evaluate(view, "sidebarIds.length").toInt(), 52);
    QCOMPARE(evaluate(view, "Object.keys(selected).join(',')").toString(), "p1");
    QTest::keyClick(window, Qt::Key_Escape);
    QVERIFY(selected().isEmpty());

    click(1);
    click(3, Qt::ControlModifier);
    click(2, Qt::NoModifier, Qt::RightButton);
    QTRY_VERIFY(evaluate(window, "groupMenu.opened").toBool());
    QCOMPARE(selected(), "g0");
    QCOMPARE(evaluate(window, "groupMenu.itemAt(0).text").toString(), "Refresh");
    QCOMPARE(evaluate(window, "groupMenu.itemAt(1).text").toString(), "Sources…");
    QCOMPARE(evaluate(window, "groupMenu.itemAt(2).text").toString(), "Copy URL");
    evaluate(window, "groupMenu.close()");
    QTRY_VERIFY(!evaluate(window, "groupMenu.visible").toBool());

    click(3);
    click(1, Qt::ControlModifier);
    auto openMenu = [&] {
        click(1, Qt::NoModifier, Qt::RightButton);
        QTRY_VERIFY(evaluate(window, "multiGroupMenu.opened").toBool());
        QCOMPARE(evaluate(window, "multiGroupMenu.count").toInt(), 3);
        QCOMPARE(evaluate(window, "menuSources.join(',')").toString(), "src,s1");
    };
    auto trigger = [&](int index) {
        evaluate(window, QString("multiGroupMenu.itemAt(%1).triggered(); multiGroupMenu.close()").arg(index));
        QTRY_VERIFY(!evaluate(window, "multiGroupMenu.visible").toBool());
    };
    openMenu();
    trigger(1);
    QTRY_COMPARE(backend.clipboard(), "https://example.invalid/src\nhttps://example.invalid/s1");
    openMenu();
    trigger(0);
    QTRY_COMPARE(evaluate(window, "backend.state.sources.filter(s => s.last_refresh).map(s => s.id).join(',')").toString(), "src,s1");
    openMenu();
    trigger(2);
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QCOMPARE(dialog->transientParent(), window);
    QCOMPARE(dialog->modality(), Qt::WindowModal);
    QVERIFY(dialog->close());
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);
    QCOMPARE(sidebar->property("count").toInt(), 52);
    openMenu();
    trigger(2);
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QTest::keyClick(dialog, Qt::Key_Return);
    QTRY_COMPARE(sidebar->property("count").toInt(), 50);
    QVERIFY(selected().isEmpty());
    QVERIFY(profiles.profile("p2").isEmpty());
    QTRY_VERIFY(sidebar->hasActiveFocus());
    QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
    QTRY_COMPARE(sidebar->property("count").toInt(), 52);
    QVERIFY(!profiles.profile("p2").isEmpty());
    evaluate(view, "showFilters()");
    QSignalSpy replies(&backend, &Backend::reply);
    QTest::keyClick(window, Qt::Key_Z, Qt::ControlModifier);
    backend.request("test_counters");
    QTRY_VERIFY(!replies.isEmpty());
    QVERIFY(std::none_of(replies.cbegin(), replies.cend(), [](const auto &reply) {
        return reply.at(1).toString() == "undo";
    }));
    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
}

void GuiTest::subscriptionRemoval()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *view = window->findChild<QObject *>("profiles");
    auto *sidebar = window->findChild<QQuickItem *>("sidebar");
    auto *dialog = window->findChild<QQuickWindow *>("removeSubscription");
    QVERIFY(view && sidebar && dialog);
    QVERIFY(!window->findChild<QQuickWindow *>("subscriptionSources"));
    backend.start();
    QTRY_COMPARE(sidebar->property("count").toInt(), 2);
    QVERIFY(QTest::qWaitForWindowActive(window));
    backend.request("connect", {{"profile", "p2"}, {"mode", "proxy"}});
    QTRY_COMPARE(desktop.marker(), "checking");
    evaluate(view, "restoreSelection('p1')");

    auto center = [](QQuickItem *item) {
        return item->mapToScene(QPointF(item->width() / 2, item->height() / 2)).toPoint();
    };
    evaluate(window, "editSources('b')");
    auto *sources = window->findChild<QQuickWindow *>("subscriptionSources");
    QVERIFY(sources && QTest::qWaitForWindowActive(sources));
    QCOMPARE(sources->transientParent(), window);
    QCOMPARE(sources->modality(), Qt::WindowModal);
    QVERIFY(sources->screen()->availableGeometry().contains(sources->geometry()));
    auto *list = sources->findChild<QQuickItem *>("sourceList");
    QVERIFY(list && list->window() == sources);
    const auto firstSource = [list]() {
        return qvariant_cast<QQuickItem *>(evaluate(list, "itemAtIndex(0)"));
    };
    QTRY_VERIFY(firstSource());
    auto *managedRemove = firstSource()->findChild<QQuickItem *>("removeSource");
    QVERIFY(managedRemove && !managedRemove->isVisible());
    auto *automatic = firstSource()->findChild<QQuickItem *>("automaticUpdates");
    QVERIFY(automatic && automatic->property("checked").toBool());
    QTest::mouseClick(sources, Qt::LeftButton, Qt::NoModifier, center(automatic));
    QTRY_VERIFY(!backend.state().value("sources").toList().first().toMap().value("automatic").toBool());
    QTRY_VERIFY(firstSource());
    auto *refresh = firstSource()->findChild<QQuickItem *>("refreshSource");
    QVERIFY(refresh && refresh->isVisible());
    QTest::mouseClick(sources, Qt::LeftButton, Qt::NoModifier, center(refresh));
    QTRY_COMPARE(backend.state().value("sources").toList().first().toMap().value("last_refresh").toInt(), 1234);
    QTest::keyClick(sources, Qt::Key_Escape);
    QTRY_VERIFY(!sources->isVisible());
    QVERIFY(QTest::qWaitForWindowActive(window));

    auto *imported = qvariant_cast<QQuickItem *>(evaluate(sidebar, "itemAtIndex(1)"));
    QVERIFY(imported);
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, center(imported));
    QTRY_VERIFY(imported->hasActiveFocus());
    QCOMPARE(view->property("sidebarGroup").toString(), "b");
    evaluate(window, "menuGroup = 'a'");

    evaluate(view, "showFilters()");
    QTest::keyClick(window, Qt::Key_Delete);
    QVERIFY(!dialog->property("visible").toBool());
    evaluate(view, "hideFilters()");
    imported->forceActiveFocus();
    QTest::keyClick(window, Qt::Key_Delete);
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QCOMPARE(dialog->property("sourceId").toString(), "src");
    QTest::keyClick(dialog, Qt::Key_Escape);
    QTRY_COMPARE(QGuiApplication::focusWindow(), window);
    QVERIFY(!dialog->isVisible());
    QCOMPARE(sidebar->property("count").toInt(), 2);
    imported->forceActiveFocus();
    QTest::keyClick(window, Qt::Key_Delete);
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QTest::keyClick(dialog, Qt::Key_Return);
    QTRY_COMPARE(sidebar->property("count").toInt(), 1);
    QTRY_VERIFY(view->property("sidebarGroup").toString().isEmpty());
    QCOMPARE(view->property("currentId").toString(), "p1");
    QVERIFY(profiles.profile("p2").isEmpty());
    QCOMPARE(backend.connection().value("phase").toString(), "disconnected");

    backend.request("test_manual_sources");
    QTRY_COMPARE(backend.state().value("sources").toList().size(), 2);
    evaluate(window, "editSources('a')");
    QVERIFY(QTest::qWaitForWindowActive(sources));
    QTRY_COMPARE(list->property("count").toInt(), 2);
    QTRY_VERIFY(firstSource());
    auto *source = firstSource();
    auto *remove = source->findChild<QQuickItem *>("removeSource");
    QVERIFY(remove && remove->isVisible());
    QTRY_VERIFY(remove->width() > 0 && source->width() > 200
                && center(remove).x() < sources->width());
    QTest::mouseClick(sources, Qt::LeftButton, Qt::NoModifier, center(remove));
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QCOMPARE(dialog->transientParent(), sources);
    QCOMPARE(dialog->property("sourceId").toString(), "manual-1");
    QTest::keyClick(dialog, Qt::Key_Enter, Qt::KeypadModifier);
    QTRY_COMPARE(backend.state().value("sources").toList().size(), 1);
    QTRY_COMPARE(QGuiApplication::focusWindow(), sources);
    QVERIFY(!dialog->isVisible());
    QCOMPARE(sidebar->property("count").toInt(), 1);
    QTRY_VERIFY(profiles.profile("p3").isEmpty());
    QVERIFY(!profiles.profile("p5").isEmpty());
    QCOMPARE(list->property("count").toInt(), 1);
    QVERIFY(sources->isVisible());
    QTRY_VERIFY(firstSource());
    auto *last = firstSource()->findChild<QQuickItem *>("removeSource");
    QVERIFY(last);
    QTRY_VERIFY(last->isVisible() && last->isEnabled() && last->width() > 0);
    QTest::mouseClick(sources, Qt::LeftButton, Qt::NoModifier, center(last));
    QTRY_COMPARE(QGuiApplication::focusWindow(), dialog);
    QCOMPARE(dialog->property("sourceId").toString(), "manual-2");
    QTest::keyClick(dialog, Qt::Key_Return);
    QTRY_VERIFY(backend.state().value("sources").toList().isEmpty());
    QTRY_VERIFY(!sources->isVisible());
    QCOMPARE(sidebar->property("count").toInt(), 1);

    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
}


void GuiTest::startupWindow_data()
{
    QTest::addColumn<QString>("mode");
    for (const auto *mode : {"populated", "empty", "activation", "tray", "rejected", "unavailable"})
        QTest::newRow(mode) << QString::fromLatin1(mode);
}

void GuiTest::startupWindow()
{
    QFETCH(QString, mode);
    const bool rejected = mode == "rejected";
    const bool unavailable = mode == "unavailable";
    const bool tray = mode == "tray";
    QTemporaryDir directory;
    QVERIFY(directory.isValid());
    QFile ui(directory.filePath("ui.json"));
    QVERIFY(ui.open(QIODevice::WriteOnly));
    ui.write(R"({"width":716,"height":534,"sort_column":3,"sort_direction":1,"grouped":true,"filters":{"3":"Sample 1"}})");
    ui.close();
    qputenv("TEST_UI_STATE_FILE", ui.fileName().toUtf8());
    qputenv("TEST_PROFILE_COUNT", mode == "empty" ? "0" : "10");
    const auto flag = rejected ? "MINIP_TEST_REJECT_SNAPSHOT" : unavailable ? "MINIP_TEST_LEGACY" : "MINIP_TEST_HOLD_SNAPSHOT";
    qputenv(flag, "1");
    const auto resetEnv = qScopeGuard([&] {
        qunsetenv(flag);
        qunsetenv("TEST_UI_STATE_FILE");
        qunsetenv("TEST_PROFILE_COUNT");
    });
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", tray);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *view = window->findChild<QObject *>("profiles");
    auto *table = window->findChild<QObject *>("table");
    QVERIFY(view && table);
    QVERIFY(!window->isVisible());
    QSignalSpy visible(window, &QWindow::visibleChanged);
    QSignalSpy resets(&profiles, &QAbstractItemModel::modelReset);
    QSignalSpy events(&backend, &Backend::eventReceived);
    QSignalSpy snapshots(&backend, &Backend::stateChanged);
    bool populatedOnShow = false;
    connect(window, &QWindow::visibleChanged, window, [&](bool shown) {
        if (shown) {
            populatedOnShow = window->property("loadedUi").toBool() && window->size() == QSize(716, 534)
                && table->property("count").toInt() == (mode == "empty" ? 0 : 2)
                && profiles.grouped() && profiles.sortColumn() == 3 && profiles.sortDirection() == 1;
        }
    });
    backend.start();
    if (rejected || unavailable) {
        QTRY_VERIFY(window->isVisible());
        QVERIFY(!window->property("problem").toString().isEmpty());
        QVERIFY(!window->property("loadedUi").toBool());
    } else {
        QTRY_VERIFY(!events.isEmpty());
        QCOMPARE(events.first().first().toString(), "test_snapshot_held");
        QVERIFY(backend.ready());
        if (mode == "activation")
            emit desktop.showWindow();
        QCOMPARE(visible.size(), 0);
        backend.request("test_release_snapshot");
        QTRY_COMPARE(snapshots.size(), 1);
        if (tray) {
            QVERIFY(!backend.foreground());
            QCOMPARE(profiles.rowCount(), 0);
            QCOMPARE(visible.size(), 0);
            emit desktop.showWindow();
            QTRY_COMPARE(snapshots.size(), 2);
        }
        QTRY_VERIFY(window->isVisible());
        QVERIFY(populatedOnShow);
        QCOMPARE(visible.size(), 1);
        QCOMPARE(resets.size(), mode == "empty" ? 0 : 1);
        QCOMPARE(profiles.matching(), mode == "empty" ? QVariantList{} : QVariantList{"p1"});
        auto *empty = window->findChild<QQuickItem *>("profileTableEmpty");
        QVERIFY(empty);
        QCOMPARE(empty->isVisible(), mode == "empty");
        QCOMPARE(snapshots.size(), tray ? 2 : 1);
    }
    backend.shutdown(false);
    QTRY_VERIFY(!backend.ready());
}

void GuiTest::backgroundWindow()
{
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *view = window->findChild<QObject *>("profiles");
    auto *table = window->findChild<QObject *>("table");
    auto *drawer = window->findChild<QObject *>("connectionDrawer");
    QVERIFY(view && table && drawer);
    backend.start();
    QTRY_COMPARE(profiles.rowCount(), 2500);

    QSignalSpy replies(&backend, &Backend::reply);
    const auto dataFor = [&](int id) {
        for (const auto &reply : replies)
            if (reply.at(0).toInt() == id)
                return reply.at(3).toMap();
        return QVariantMap();
    };

    evaluate(view, "restoreSelection('p3'); editFilter(3, 'Sample'); trafficOpen = true");
    drawer->setProperty("currentTab", 1);
    QTRY_COMPARE(backend.coreLog()->rowCount(), 2);
    evaluate(table, "positionViewAtIndex(200, ListView.Beginning)");
    const auto anchor = [&] { return profiles.keyAt(evaluate(view, "firstVisibleRow()").toInt()); };
    const QString key = anchor();
    QVERIFY(!key.isEmpty());

    const int before = backend.request("test_counters");
    QTRY_VERIFY(!dataFor(before).isEmpty());
    int expectedSnapshots = dataFor(before).value("snapshots").toInt();
    int expectedRows = 2500;
    for (bool minimize : {false, true}) {
        if (minimize) {
            window->showMinimized();
        } else {
            // The resize debounce is still pending when the window is hidden.
            evaluate(window, "width = 1160");
            QTRY_VERIFY(evaluate(window, "rememberLayout.running").toBool());
            window->hide();
        }
        QTRY_VERIFY(!backend.foreground());
        if (minimize)
            QCOMPARE(window->visibility(), QWindow::Minimized);
        QTRY_COMPARE(backend.coreLog()->rowCount(), 0);
        const int change = backend.request("test_background");
        QTRY_VERIFY(!dataFor(change).isEmpty());
        const int nextRevision = dataFor(change).value("revision").toInt();
        QTRY_VERIFY(desktop.status().contains("Recovering"));
        QTest::qWait(150);
        QCOMPARE(profiles.rowCount(), expectedRows);
        QVERIFY(backend.state().value("revision").toInt() < nextRevision);
        const int hidden = backend.request("test_counters");
        QTRY_VERIFY(!dataFor(hidden).isEmpty());
        QCOMPARE(dataFor(hidden).value("snapshots").toInt(), expectedSnapshots);

        window->showNormal();
        QTRY_VERIFY(backend.foreground());
        QTRY_COMPARE(backend.state().value("revision").toInt(), nextRevision);
        QCOMPARE(backend.state().value("ui").toMap().value("width").toInt(), 1160);
        --expectedRows;
        QTRY_COMPARE(profiles.rowCount(), expectedRows);
        QCOMPARE(view->property("currentId").toString(), "p3");
        QCOMPARE(evaluate(view, "filters[3]").toString(), "Sample");
        QCOMPARE(anchor(), key);
        const int visible = backend.request("test_counters");
        QTRY_VERIFY(!dataFor(visible).isEmpty());
        QCOMPARE(dataFor(visible).value("snapshots").toInt(), ++expectedSnapshots);
    }

    drawer->setProperty("currentTab", 2);
    QTRY_VERIFY(backend.applicationLog()->rowCount() > 0);
    window->hide();
    QTRY_VERIFY(!backend.foreground());
    QCOMPARE(backend.applicationLog()->rowCount(), 0);
    QSignalSpy inserts(backend.applicationLog(), &QAbstractItemModel::rowsInserted);
    const int burst = backend.request("test_activity_burst");
    QTRY_VERIFY(std::any_of(replies.cbegin(), replies.cend(), [burst](const auto &reply) {
        return reply.at(0).toInt() == burst;
    }));
    QCOMPARE(inserts.count(), 0);
    QCOMPARE(backend.applicationLog()->rowCount(), 0);

    window->showNormal();
    QTRY_COMPARE(backend.applicationLog()->rowCount(), 511);
    QVERIFY(backend.applicationLog()->property("evicted").toInt() > 0);
    auto *applicationRows = window->findChild<QQuickItem *>("applicationLogRows");
    QVERIFY(applicationRows);
    QTRY_VERIFY(applicationRows->property("atYEnd").toBool());
    const qreal appY = applicationRows->property("contentY").toReal();
    wheel(window, applicationRows, QPoint(0, 13), QPoint(), Qt::ScrollUpdate);
    QCOMPARE(applicationRows->property("contentY").toReal(), appY - 19.5);
    wheel(window, applicationRows, QPoint(0, 41), QPoint(), Qt::ScrollMomentum);
    QCOMPARE(applicationRows->property("contentY").toReal(), appY - 19.5);
    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
}

void GuiTest::liveRanks_data()
{
    QTest::addColumn<bool>("grouped");
    QTest::newRow("list") << false;
    QTest::newRow("groups") << true;
}

void GuiTest::liveRanks()
{
    QFETCH(bool, grouped);
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", false);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    QVERIFY(window);
    auto *view = window->findChild<QObject *>("profiles");
    auto *table = window->findChild<QQuickItem *>("table");
    QVERIFY(view && table);
    backend.start();
    QTRY_VERIFY(profiles.rowCount() >= 128);
    profiles.setGrouped(grouped);
    profiles.cycleSort(6);
    QSignalSpy resets(&profiles, &QAbstractItemModel::modelReset);
    QSignalSpy states(&backend, &Backend::stateChanged);
    QSignalSpy replies(&backend, &Backend::reply);
    const auto dataFor = [&](int id) -> QVariantMap {
        for (const auto &reply : replies)
            if (reply.at(0).toInt() == id && reply.at(2).toBool())
                return reply.at(3).toMap();
        return {};
    };
    const int initial = backend.request("test_counters");
    QTRY_VERIFY(!dataFor(initial).isEmpty());
    const int snapshots = dataFor(initial).value("snapshots").toInt();
    const int cellsRole = profiles.roleNames().key("cells");
    const auto cell = [&](const QString &id, int column) {
        return profiles.data(profiles.index(profiles.indexOf(id)), cellsRole).toList().value(column).toString();
    };
    const auto rank = [](const QString &id, double place, int headers, double rate) -> QVariantMap {
        return {{"profile", id}, {"place", place}, {"estimated_ms", 300},
                {"headers_us", headers}, {"mbps", rate}};
    };
    const auto chunk = [&](int revision, const QVariantList &changes, QVariantMap fields = {}) {
        fields.insert("revision", revision);
        fields.insert("changes", changes);
        return backend.request("test_rank_chunk", fields);
    };

    table->forceActiveFocus();
    evaluate(view, "restoreSelection('p3')");
    evaluate(table, "positionViewAtIndex(12, ListView.Beginning)");
    QTRY_VERIFY(table->hasActiveFocus());
    const auto anchor = [&] { return profiles.keyAt(evaluate(view, "firstVisibleRow()").toInt()); };
    const QString anchored = anchor();
    QVERIFY(!anchored.isEmpty());
    QPersistentModelIndex tracked(profiles.index(profiles.indexOf("p3")));

    backend.request("test_rank_begin", {{"operation", 40}});
    chunk(1, {rank("p2", 1.5, 12000, 50)}, {{"last", false}});
    QTest::qWait(130);
    QVERIFY(cell("p2", 6).isEmpty());
    chunk(1, {rank("p1", 1.5, 40000, 100), rank("p3", 3, 150000, 20)},
          {{"offset", 1}});
    QTRY_COMPARE(cell("p2", 6), cell("p1", 6));
    QVERIFY(!cell("p2", 6).isEmpty());
    QCOMPARE(anchor(), anchored);
    QCOMPARE(view->property("currentId").toString(), "p3");
    QVERIFY(evaluate(view, "selected.p3").toBool());
    QVERIFY(table->hasActiveFocus());
    QCOMPARE(profiles.keyAt(tracked.row()), "p3");

    // A real delegate must follow the reordered model, including its roles.
    const auto visibleDelegate = [&] {
        const auto row = profiles.indexOf("p2");
        return evaluate(table, QString("positionViewAtIndex(%1, ListView.Beginning); forceLayout(); "
                                       "itemAtIndex(%1)?.profileId + ':' + itemAtIndex(%1)?.cells[6]")
                               .arg(row)).toString();
    };
    QTRY_COMPARE(visibleDelegate(), QString("p2:") + cell("p2", 6));
    QCOMPARE(profiles.profileAt(grouped ? profiles.groupIndex("b") + 1 : 0),
             grouped ? "p2" : "p1");

    profiles.cycleSort(6);
    QCOMPARE(profiles.profileAt(grouped ? profiles.groupIndex("a") + 1 : 0), "p5");
    QVERIFY(cell(profiles.profileAt(profiles.rowCount() - 1), 6).isEmpty());

    // Filter specifically on a measurement, with one row entering and another leaving.
    profiles.cycleSort(5);
    profiles.filter(4, "12.0");
    QCOMPARE(profiles.matching(), QVariantList{"p2"});
    if (grouped)
        QCOMPARE(profiles.groupIndex("a"), -1);
    resets.clear(); // Applying a filter manually is allowed to reset the view.
    chunk(2, {rank("p2", 4, 45000, 3), rank("p4", 1, 12000, 100)},
          {{"network_generation", 0}});
    chunk(2, {rank("p2", 4, 45000, 3), rank("p4", 1, 12000, 100)},
          {{"operation", 39}});
    QTest::qWait(150);
    QCOMPARE(profiles.matching(), QVariantList{"p2"});
    chunk(2, {rank("p2", 4, 45000, 3), rank("p4", 1, 12000, 100)});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p4"});
    QCOMPARE(resets.size(), 0);

    // Skip revision 3. The checkpoint restores the whole ranking by ID,
    // including rows omitted from the received delta.
    const QVariantList checkpoint{rank("p6", 1, 12000, 110), rank("p4", 2, 12000, 50)};
    chunk(4, {rank("p4", 2, 12000, 50)}, {{"checkpoint", checkpoint}});
    QTRY_COMPARE(profiles.matching(), (QVariantList{"p4", "p6"}));
    QCOMPARE(resets.size(), 0);
    const int lowCost = backend.request("test_counters");
    QTRY_VERIFY(!dataFor(lowCost).isEmpty());
    QCOMPARE(dataFor(lowCost).value("snapshots").toInt(), snapshots);
    QCOMPARE(dataFor(lowCost).value("rank_recoveries").toInt(), 1);
    QCOMPARE(states.size(), 0);

    // A missing last part also recovers when the stream goes quiet.
    chunk(5, {rank("p4", 2, 67000, 50)},
          {{"last", false}, {"checkpoint", QVariantList{rank("p6", 1, 12000, 110)}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p6"});
    QCOMPARE(resets.size(), 0);
    backend.request("test_rank_watermark",
                    {{"revision", 6}, {"checkpoint", QVariantList{rank("p8", 1, 12000, 110)}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p8"});
    profiles.clearFilters();
    profiles.filter(6, "1");
    QCOMPARE(profiles.matching(), QVariantList{"p8"});
    resets.clear();
    const int partial = chunk(7, {rank("p3", 1, 12000, 50)}, {{"last", false}});
    QTRY_VERIFY(std::any_of(replies.cbegin(), replies.cend(), [partial](const auto &reply) {
        return reply.at(0).toInt() == partial;
    }));
    backend.request("cancel", {{"operation", 40}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p1"});
    if (grouped) {
        QCOMPARE(profiles.rowCount(), 2);
        QCOMPARE(profiles.keyAt(0), "group:a");
        QCOMPARE(profiles.groupIndex("b"), -1);
    }
    QCOMPARE(resets.size(), 0);

    backend.request("test_rank_begin", {{"operation", 41}});
    chunk(1, {rank("p4", 1, 12000, 100), QVariantMap{{"profile", "p1"}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p4"});
    const QVariantMap outcome{{"outcome", "probed"}, {"headers_us", 43210}};
    backend.request("test_rank_publish", {{"ranks", QVariantList{rank("p2", 1, 12000, 60)}},
                                          {"outcomes", QVariantMap{{"p3", outcome}}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p2"});
    QCOMPARE(resets.size(), 0);
    profiles.clearFilters();
    QCOMPARE(cell("p3", 4), "43.2 ms");
    backend.request("test_rank_begin", {{"operation", 42}});
    backend.request("test_rank_publish", {{"ranks", QVariantList{rank("p2", 1, 12000, 60)}},
                                          {"outcomes", QVariantMap{}}});
    QTRY_VERIFY(cell("p3", 4).isEmpty());
    resets.clear();

    states.clear();
    const int save = backend.request("set_ui", {{"value", QVariantMap{{"width", 1130}, {"height", 680}}}});
    QTRY_COMPARE(dataFor(save).value("ui").toMap().value("width").toInt(), 1130);
    QCOMPARE(backend.state().value("ui").toMap().value("height").toInt(), 680);
    QTest::qWait(150);
    QCOMPARE(states.size(), 0);
    QCOMPARE(resets.size(), 0);
    const int after = backend.request("test_counters");
    QTRY_VERIFY(!dataFor(after).isEmpty());
    QCOMPARE(dataFor(after).value("snapshots").toInt(), snapshots + 2);
    QCOMPARE(dataFor(after).value("rank_recoveries").toInt(), 3);

    // Keep the live rank until the committed snapshot arrives, even on Cancel.
    backend.request("test_rank_begin", {{"operation", 43}});
    const auto confirmed = rank("p4", 1, 12000, 100);
    chunk(1, {confirmed});
    QTRY_COMPARE(cell("p4", 5), "100.00 Mbps");
    const QVariantMap screening{{"outcome", "screening"}, {"headers_us", 2500},
                                {"body_us", 3000}, {"bytes", 15000}};
    const int cancel = backend.request("test_rank_publish",
        {{"phase", "cancelled"}, {"hold", true}, {"ranks", QVariantList{confirmed}},
         {"outcomes", QVariantMap{{"p3", screening}}}});
    QTRY_VERIFY(std::any_of(replies.cbegin(), replies.cend(), [cancel](const auto &reply) {
        return reply.at(0).toInt() == cancel && reply.at(2).toBool();
    }));
    QTest::qWait(150);
    QCOMPARE(cell("p4", 5), "100.00 Mbps");
    backend.request("test_rank_release");
    QTRY_COMPARE(cell("p3", 5), "~40.00 Mbps");
    QCOMPARE(cell("p3", 4), "~2.5 ms");
    QVERIFY(cell("p3", 6).isEmpty());
    QCOMPARE(cell("p4", 5), "100.00 Mbps");
    QCOMPARE(resets.size(), 0);

    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.size(), 1);
}

void GuiTest::benchmark()
{
    if (qEnvironmentVariableIsEmpty("TEST_PERFORMANCE"))
        QSKIP("Performance scenario runs only on request");
    Backend backend;
    Desktop desktop(backend);
    ProfileTable profiles(backend);
    QQmlApplicationEngine engine;
    engine.addImageProvider("status", new StatusIcon);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.rootContext()->setContextProperty("desktop", &desktop);
    engine.rootContext()->setContextProperty("profileTable", &profiles);
    engine.rootContext()->setContextProperty("startInTray", true);
    engine.load(QUrl::fromLocalFile(QStringLiteral(APP_DIR "/Main.qml")));
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
    auto *table = window->findChild<QQuickItem *>("table");
    QVERIFY(window && table);
    window->setFlag(Qt::WindowDoesNotAcceptFocus, true);
    QScreen *panel = nullptr;
    for (auto *screen : QGuiApplication::screens()) {
        if (screen->name().startsWith("eDP")) {
            panel = screen;
            break;
        }
    }
    QVERIFY(panel);
    window->setScreen(panel);
    window->setPosition(panel->geometry().topLeft() + QPoint(40, 40));
    window->show();
    QVERIFY(QTest::qWaitForWindowExposed(window));
    panel = window->screen();
    backend.start();
    QTRY_COMPARE(profiles.rowCount(), qEnvironmentVariableIntValue("TEST_PROFILE_COUNT"));
    profiles.cycleSort(5);
    QTest::qWait(500);

    using Clock = std::chrono::steady_clock;
    auto last = Clock::time_point();
    std::vector<double> intervals;
    std::mutex lock;
    auto frames = connect(window, &QQuickWindow::frameSwapped, this, [&] {
        std::lock_guard guard(lock);
        const auto now = Clock::now();
        if (last != Clock::time_point())
            intervals.push_back(std::chrono::duration<double, std::milli>(now - last).count());
        last = now;
    }, Qt::DirectConnection);
    auto *content = qvariant_cast<QQuickItem *>(table->property("contentItem"));
    int delegates = 0;
    int tick = 0;
    QTimer driver;
    driver.setTimerType(Qt::PreciseTimer);
    driver.start(8);
    connect(&driver, &QTimer::timeout, this, [&] {
        table->setProperty("contentY", table->property("contentY").toDouble() + 8.0);
        const double wave = std::sin(++tick / 12.);
        window->resize(1160 + int(40 * wave), 680 + int(28 * wave));
        int count = 0;
        for (auto *item : content->childItems())
            count += item->metaObject()->indexOfProperty("profileId") >= 0;
        delegates = std::max(delegates, count);
    });
    backend.request("test_performance");
    QEventLoop interval;
    QTimer::singleShot(3400, &interval, &QEventLoop::quit);
    interval.exec();
    driver.stop();
    disconnect(frames);
    window->hide();
    {
        std::lock_guard guard(lock);
        QVERIFY2(intervals.size() > 5, "No exposed frames");
        std::sort(intervals.begin(), intervals.end());
        const auto framePeriod = 1000 / panel->refreshRate();
        int dropped = 0;
        for (double interval : intervals)
            dropped += std::max(0, qRound(interval / framePeriod) - 1);
        qInfo().noquote() << QString("Render test on %1 (%2 Hz), %3 profiles, %4 intervals, p50=%5 ms, p95=%6 ms, "
                                    "max=%7 ms, estimated missed periods=%8, peak profile delegates=%9")
            .arg(panel->name()).arg(panel->refreshRate()).arg(profiles.rowCount()).arg(intervals.size())
            .arg(intervals.at(intervals.size() / 2), 0, 'f', 2)
            .arg(intervals.at(intervals.size() * 95 / 100), 0, 'f', 2)
            .arg(intervals.back(), 0, 'f', 2).arg(dropped).arg(delegates);
    }
    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
}

int main(int argc, char **argv)
{
    MinipApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);
    if (qEnvironmentVariableIsEmpty("QT_QUICK_CONTROLS_STYLE"))
        QQuickStyle::setStyle("Fusion");
    GuiTest test;
    return QTest::qExec(&test, argc, argv);
}
#include "GuiTest.moc"
