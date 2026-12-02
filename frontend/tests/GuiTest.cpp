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

class GuiTest : public QObject
{
    Q_OBJECT
private slots:
    void essentialPaths();
    void stdoutClosure();
    void benchmark();
};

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
    auto *rejections = window->findChild<QObject *>("rejectionDialog");
    QVERIFY(view && table && sidebar && menu && operations && confirmation && advanced && editor && rejections);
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
    QVERIFY(!view->property("filtersVisible").toBool());
    QTest::keyClick(window, Qt::Key_Escape);
    QTRY_VERIFY(!evaluate(window, "groupDialog.visible").toBool());

    auto *header = window->findChild<QQuickItem *>("headerStrip");
    QVERIFY(header);
    const int latencyX = evaluate(view, "widths.slice(0, 5).reduce((x, _, column) => x + cellWidth(column), 0)")
        .toInt() + 10;
    const auto latencyHeader = header->mapToScene(QPointF(latencyX, header->height() / 2)).toPoint();
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortColumn(), 5);
    QCOMPARE(profiles.sortDirection(), 1);
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortDirection(), -1);
    QTest::mouseClick(window, Qt::LeftButton, Qt::NoModifier, latencyHeader);
    QCOMPARE(profiles.sortDirection(), 0);

    profiles.cycleSort(7);
    QCOMPARE(profiles.keyAt(0), "p0");
    profiles.cycleSort(7);
    QCOMPARE(profiles.keyAt(0), "p2499");
    profiles.cycleSort(7);
    QCOMPARE(profiles.keyAt(0), "p0");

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
    QTRY_VERIFY(!menu->property("opened").toBool());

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
    const int rowHeight = evaluate(view, "rowHeight").toInt();
    const QPoint start = sidebar->mapToScene(QPointF(30, rowHeight / 2.)).toPoint();
    const QPoint end = start + QPoint(0, rowHeight);
    QTest::mousePress(window, Qt::LeftButton, Qt::NoModifier, start);
    QTest::mouseMove(window, start + QPoint(0, 15));
    QTest::mouseMove(window, end);
    QTest::mouseRelease(window, Qt::LeftButton, Qt::NoModifier, end);
    QTRY_COMPARE_WITH_TIMEOUT(profiles.keyAt(0), "group:b", 2000);
    profiles.setGrouped(false);

    backend.copy("synthetic paste");
    evaluate(window, "paste('b')");
    QVERIFY(window->property("problem").toString().contains("manual group"));
    evaluate(window, "paste('a')");
    QTRY_VERIFY(rejections->property("opened").toBool());
    QVERIFY(rejections->property("report").toString().contains("Entry 2: Unsupported option"));
    evaluate(rejections, "close()");

    backend.request("connect", {{"profile", "p1"}, {"mode", "proxy"}});
    QTRY_COMPARE(desktop.marker(), "checking");
    QTRY_COMPARE(cells("p1").at(2).toString(), "sing-box");
    // An unrelated user-facing error survives a failed check and its recovery.
    evaluate(window, "paste('b')");
    const auto unrelated = window->property("problem").toString();
    QVERIFY(unrelated.contains("manual group"));
    backend.request("verify");
    QTRY_COMPARE(desktop.marker(), "unavailable");
    QTRY_VERIFY(evaluate(operations, "!!finished[20]").toBool());
    QVERIFY(desktop.healthTip().contains("Controlled service unavailable"));
    QCOMPARE(window->property("problem").toString(), unrelated);
    backend.request("test_verified");
    QTRY_COMPARE(desktop.marker(), "connected");
    QVERIFY(!desktop.healthTip().contains("Controlled service unavailable"));
    QCOMPARE(window->property("problem").toString(), unrelated);

    profiles.setGrouped(true);
    profiles.cycleSort(4);
    evaluate(window, "menuProfiles = ['p1', 'p2']; requestScan(true)");
    QTRY_COMPARE(evaluate(operations, "running[25] && running[25].reported").toInt(), 1);
    QCOMPARE(cells("p1").at(4).toString(), "100.00 Mbps");
    QVERIFY(cells("p2").at(4).toString().startsWith("~"));
    QCOMPARE(profiles.keyAt(profiles.groupIndex("b") + 1), "p2");
    evaluate(operations, "cancel(25)");
    QTRY_COMPARE(evaluate(operations, "Object.keys(running).length").toInt(), 0);
    QTRY_VERIFY(cells("p2").at(4).toString().isEmpty());
    QCOMPARE(profiles.keyAt(profiles.groupIndex("b") + 1), "p0");
    profiles.setGrouped(false);
    backend.request("test_scan_failure");
    QTRY_VERIFY(window->property("problem").toString().contains("VPN core is missing"));
    QVERIFY(cells("p2").at(4).toString().isEmpty());
    QCOMPARE(cells("p1").at(4).toString(), "100.00 Mbps");

    evaluate(window, "editSettings()");
    QTRY_VERIFY(advanced->property("opened").toBool());
    evaluate(advanced, "update('deep_scan', true); apply(draft)");
    QTRY_VERIFY(!advanced->property("opened").toBool());
    QTRY_VERIFY(backend.state().value("settings").toMap().value("deep_scan").toBool());

    evaluate(editor, "edit(); choose(3); save(false)");
    QTRY_VERIFY(editor->property("feedback").toString().contains("Line 2"));
    evaluate(editor, "close()");
    backend.request("preview_import", {{"path", "/tmp/mock.minip"}});
    QTRY_VERIFY(confirmation->property("opened").toBool());
    evaluate(confirmation, "accept()");
    QTRY_VERIFY(profiles.grouped());

    QSignalSpy stopped(&backend, &Backend::stopped);
    backend.shutdown(false);
    QTRY_COMPARE(stopped.count(), 1);
    QVERIFY(desktop.marker().isEmpty());
}

void GuiTest::stdoutClosure()
{
    Backend backend;
    backend.start();
    QTRY_VERIFY(backend.ready());
    backend.request("test_eof");
    QTRY_VERIFY_WITH_TIMEOUT(!backend.ready(), 500);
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
    profiles.cycleSort(4);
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
