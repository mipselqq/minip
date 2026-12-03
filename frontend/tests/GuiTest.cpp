#include "Backend.h"
#include "Desktop.h"
#include "ProfileTable.h"
#include "StatusIcon.h"

#include <QApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQmlExpression>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QSignalSpy>
#include <QScreen>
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
    void stdoutClosure();
    void backgroundWindow();
    void connectionModes();
    void connectionTests();
    void subscriptionRemoval();
    void liveRanks_data();
    void liveRanks();
    void benchmark();
};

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

    evaluate(window, "advanced.edit()");
    QTRY_VERIFY(evaluate(window, "advanced.opened").toBool());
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
    backend.request("test_started");
    QTRY_COMPARE(phase(), "active");
    stopShortcut();
    QTRY_COMPARE(phase(), "disconnected");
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
    auto *confirmation = window->findChild<QObject *>("confirmation");
    auto *advanced = window->findChild<QObject *>("advanced");
    auto *editor = window->findChild<QObject *>("routingEditor");
    auto *drawer = window->findChild<QQuickItem *>("connectionDrawer");
    auto *connectionRows = window->findChild<QObject *>("connectionRows");
    auto *coreRows = window->findChild<QObject *>("coreLogRows");
    auto *coreLevel = window->findChild<QObject *>("coreLogLevel");
    QVERIFY(view && table && sidebar && menu && operations && confirmation && advanced && editor);
    QVERIFY(drawer && connectionRows && coreRows && coreLevel);
    backend.start();
    QTRY_COMPARE(profiles.rowCount(), 2500);
    QVERIFY(table->height() > 200);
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

    window->setWidth(900);
    QTRY_VERIFY(table->width() < table->property("contentWidth").toReal());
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
    QTest::keyClick(window, Qt::Key_Slash);
    QTRY_COMPARE(window->activeFocusItem(), filter);
    QCOMPARE(filter->property("text").toString(), "/");
    evaluate(view, "clearFilters()");
    QTRY_COMPARE(filter->property("text").toString(), "");
    QTRY_COMPARE(profiles.rowCount(), 2500);
    QTest::keyClick(window, Qt::Key_Escape);

    evaluate(window, "groupDialog.edit()");
    QTRY_VERIFY(evaluate(window, "groupDialog.opened").toBool());
    QTest::keyClick(window, Qt::Key_Slash);
    QCOMPARE(evaluate(window, "groupDialog.contentItem.text").toString(), "/");
    backend.copy("clipboard");
    QTest::keyClick(window, Qt::Key_V, Qt::ControlModifier);
    QCOMPARE(evaluate(window, "groupDialog.contentItem.text").toString(), "/clipboard");
    QVERIFY(!view->property("filtersVisible").toBool());
    QTest::keyClick(window, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "groupDialog.visible").toBool());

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
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, first);
    QTRY_COMPARE(view->property("currentId").toString(), "p0");
    QTest::mouseClick(window, Qt::LeftButton, Qt::ControlModifier, second);
    QTRY_COMPARE(evaluate(view, "Object.keys(selected).join(',')").toString(), "p0,p1");
    QTest::mouseClick(window, Qt::RightButton, Qt::NoModifier, first);
    QTRY_VERIFY(menu->property("opened").toBool());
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
    evaluate(view, "sidebarGroup = ''");
    const QPoint edge = sidebar->mapToScene(QPointF(30, rowHeight - 2)).toPoint();
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, edge);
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
    QTRY_VERIFY(evaluate(window, "subscriptionDialog.opened").toBool());
    QCOMPARE(evaluate(window, "subscriptionDialog.contentItem.text").toString(),
             "https://example.invalid/subscription");
    QCOMPARE(evaluate(window, "subscriptionDialog.group").toString(), "");
    QTest::keyClick(window, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "subscriptionDialog.visible").toBool());

    evaluate(view, "focusTable()");
    backend.copy("vless://synthetic");
    QTest::keyClick(window, Qt::Key_V, Qt::ControlModifier);
    QTRY_VERIFY(evaluate(window, "clipboardDialog.opened").toBool());
    evaluate(window, "clipboardDialog.submit()");
    QTRY_VERIFY(!evaluate(window, "clipboardDialog.visible").toBool());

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
    auto *applicationLog = backend.applicationLog();
    QStringList appMessages;
    for (int i = 0; i < applicationLog->rowCount(); ++i)
        appMessages.append(applicationLog->index(i, 0).data(Qt::UserRole).toMap().value("message").toString());
    const QString activity = appMessages.join('\n');
    QVERIFY(activity.contains("Checking connectivity"));
    QVERIFY(!activity.contains("Requested:") && !activity.contains("Accepted:"));
    int rejectionWarnings = 0;
    for (int i = 0; i < applicationLog->rowCount(); ++i) {
        const auto entry = applicationLog->index(i, 0).data(Qt::UserRole).toMap();
        if (entry.value("severity").toString() == "warn"
                && entry.value("message").toString().contains("Incompatible entries skipped: 1"))
            ++rejectionWarnings;
    }
    QCOMPARE(rejectionWarnings, 1);
    auto *applicationLevel = window->findChild<QObject *>("applicationLogLevel");
    auto *applicationRows = window->findChild<QQuickItem *>("applicationLogRows");
    QVERIFY(applicationLevel && applicationRows);
    applicationLevel->setProperty("currentIndex", 2);
    QQuickItem *copyDebug = nullptr;
    const auto visibleCopy = [&] {
        for (auto *button : applicationRows->findChildren<QQuickItem *>("copyLogDebugInfo"))
            if (button->isVisible())
                return button;
        return static_cast<QQuickItem *>(nullptr);
    };
    QTRY_VERIFY((copyDebug = visibleCopy()));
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
    QTRY_VERIFY(advanced->property("opened").toBool());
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
    QTRY_VERIFY(!advanced->property("opened").toBool());
    QTRY_COMPARE(backend.state().value("settings").toMap().value("preferred_core").toString(), "sing_box");

    evaluate(editor, "edit(); choose(3); save(false)");
    QTRY_VERIFY(editor->property("feedback").toString().contains("Line 2"));
    evaluate(editor, "close()");
    backend.request("preview_import", {{"path", "/tmp/mock.minip"}});
    QTRY_VERIFY(confirmation->property("opened").toBool());
    evaluate(confirmation, "accept()");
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
    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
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
    auto *dialog = window->findChild<QObject *>("removeSubscription");
    auto *sources = window->findChild<QObject *>("subscriptionSources");
    QVERIFY(view && sidebar && dialog && sources);
    backend.start();
    QTRY_COMPARE(sidebar->property("count").toInt(), 2);
    QVERIFY(QTest::qWaitForWindowActive(window));
    backend.request("connect", {{"profile", "p2"}, {"mode", "proxy"}});
    QTRY_COMPARE(desktop.marker(), "checking");
    evaluate(view, "restoreSelection('p1')");

    auto center = [](QQuickItem *item) {
        return item->mapToScene(QPointF(item->width() / 2, item->height() / 2)).toPoint();
    };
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
    QTRY_VERIFY(dialog->property("opened").toBool());
    QCOMPARE(dialog->property("sourceId").toString(), "src");
    QTest::keyClick(window, Qt::Key_Escape);
    QTRY_VERIFY(!dialog->property("visible").toBool());
    QCOMPARE(sidebar->property("count").toInt(), 2);
    imported->forceActiveFocus();
    QTest::keyClick(window, Qt::Key_Delete);
    QTRY_VERIFY(dialog->property("opened").toBool());
    evaluate(dialog, "submit()");
    QTRY_COMPARE(sidebar->property("count").toInt(), 1);
    QTRY_VERIFY(view->property("sidebarGroup").toString().isEmpty());
    QCOMPARE(view->property("currentId").toString(), "p1");
    QVERIFY(profiles.profile("p2").isEmpty());
    QCOMPARE(backend.connection().value("phase").toString(), "disconnected");

    backend.request("test_manual_sources");
    QTRY_COMPARE(backend.state().value("sources").toList().size(), 2);
    evaluate(sources, "edit('a')");
    QTRY_VERIFY(sources->property("opened").toBool());
    QQuickItem *source = nullptr;
    QTRY_VERIFY((source = qvariant_cast<QQuickItem *>(evaluate(sources, "contentItem.itemAtIndex(0)"))));
    auto *remove = source->findChild<QQuickItem *>("removeSource");
    QVERIFY(remove && remove->isVisible());
    QTRY_VERIFY(remove->width() > 0 && source->width() > 200
                && center(remove).x() < window->width());
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, center(remove));
    QTRY_VERIFY(dialog->property("opened").toBool());
    QCOMPARE(dialog->property("sourceId").toString(), "manual-1");
    evaluate(dialog, "submit()");
    QTRY_COMPARE(backend.state().value("sources").toList().size(), 1);
    QCOMPARE(sidebar->property("count").toInt(), 1);
    QTRY_VERIFY(profiles.profile("p3").isEmpty());
    QVERIFY(!profiles.profile("p5").isEmpty());
    QCOMPARE(evaluate(sources, "contentItem.count").toInt(), 1);

    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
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
    backend.request("cancel", {{"operation", 40}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p1"});
    QCOMPARE(resets.size(), 0);

    backend.request("test_rank_begin", {{"operation", 41}});
    chunk(1, {rank("p4", 1, 12000, 100), QVariantMap{{"profile", "p1"}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p4"});
    backend.request("test_rank_publish", {{"ranks", QVariantList{rank("p2", 1, 12000, 60)}}});
    QTRY_COMPARE(profiles.matching(), QVariantList{"p2"});
    QCOMPARE(resets.size(), 0);

    states.clear();
    const int save = backend.request("set_ui", {{"value", QVariantMap{{"width", 1130}, {"height", 680}}}});
    QTRY_COMPARE(dataFor(save).value("ui").toMap().value("width").toInt(), 1130);
    QCOMPARE(backend.state().value("ui").toMap().value("height").toInt(), 680);
    QTest::qWait(150);
    QCOMPARE(states.size(), 0);
    QCOMPARE(resets.size(), 0);
    const int after = backend.request("test_counters");
    QTRY_VERIFY(!dataFor(after).isEmpty());
    QCOMPARE(dataFor(after).value("snapshots").toInt(), snapshots + 1);
    QCOMPARE(dataFor(after).value("rank_recoveries").toInt(), 3);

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
    QApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);
    if (qEnvironmentVariableIsEmpty("QT_QUICK_CONTROLS_STYLE"))
        QQuickStyle::setStyle("Fusion");
    GuiTest test;
    return QTest::qExec(&test, argc, argv);
}
#include "GuiTest.moc"
