#include "ProfileTable.h"
#include "Backend.h"

#include <QLocale>
#include <QtMath>
#include <algorithm>
#include <limits>
#include <utility>

namespace {
enum Role { Header = Qt::UserRole + 1, ProfileId, GroupId, GroupName, Cells, Reason, Estimate, Missing, MeasurementTip, RateValue, HeadersValue };

QString coreName(const QVariant &core)
{
    const QString name = core.toString();
    if (name == "xray")
        return QStringLiteral("Xray");
    if (name == "sing_box")
        return QStringLiteral("sing-box");
    if (name == "mihomo")
        return QStringLiteral("Mihomo");
    return name;
}

QString displayNumber(const QVariant &value, int precision, const QString &unit = {})
{
    if (value.isNull())
        return {};
    return QLocale().toString(value.toDouble(), 'f', precision) + unit;
}

QString displayRank(const QVariant &value)
{
    if (value.isNull())
        return {};
    const double rank = value.toDouble();
    return displayNumber(value, rank == qFloor(rank) ? 0 : 1);
}

QString displayBytes(const QVariant &value, bool hideZero = false)
{
    if (value.isNull())
        return {};
    const auto bytes = value.toLongLong();
    return hideZero && bytes == 0 ? QString() : QLocale().formattedDataSize(bytes);
}

QVariant addTraffic(const QVariant &persisted, const QVariant &session)
{
    if (session.isNull())
        return persisted;
    const auto committed = persisted.toULongLong();
    const auto live = session.toULongLong();
    return committed + qMin(live, std::numeric_limits<qulonglong>::max() - committed);
}

bool isNumeric(int column)
{
    return column == 0 || column >= 4;
}
}

ProfileTable::ProfileTable(Backend &backend, QObject *parent)
    : QAbstractListModel(parent), m_backend(backend)
{
    m_refreshTimer.setSingleShot(true);
    m_refreshTimer.setInterval(80);
    connect(&m_refreshTimer, &QTimer::timeout, this, [this] {
        if (m_fullRefresh || !updateMeasurements())
            rebuild();
        if (m_scan && !m_scanPublishing)
            emit scanProgress(m_scan, m_provisional.size(), m_scanTotal);
    });
    connect(&backend, &Backend::foregroundChanged, this, [this] {
        if (!m_backend.foreground()) {
            m_refreshTimer.stop();
            m_waitingForForegroundSnapshot = true;
        }
    });
    connect(&backend, &Backend::stateChanged, this, [this] {
        if (!m_backend.foreground())
            return;
        const bool resumed = std::exchange(m_waitingForForegroundSnapshot, false);
        m_refreshTimer.stop();
        m_ranksCurrent = true;
        if (m_scanPublishing) {
            clearScan();
            m_outcomesCurrent = true;
        } else if (resumed && m_backend.state().contains("scan")
                   && m_backend.state().value("scan").toLongLong() != m_scan) {
            clearScan();
        }
        rebuild();
        if (m_scan && !resumed)
            emit scanProgress(m_scan, m_provisional.size(), m_scanTotal);
    });
    connect(&backend, &Backend::eventReceived, this, &ProfileTable::processEvent);
    connect(&backend, &Backend::connectionChanged, this, [this] {
        const auto connection = m_backend.connection();
        const auto active = connection.value("active").toMap();
        const QVariant network = connection.value("network");
        const QVariantList values = {network, active.value("profile"), active.value("core"),
                                     active.value("adapter_reason"), active.value("rx"), active.value("tx"),
                                     active.value("health").toMap().value("result").toMap().value("headers_us")};
        if (m_liveValues == values)
            return;
        const bool changedNetwork = m_liveValues.value(0) != network;
        if (changedNetwork || connection.isEmpty()) {
            m_ranksCurrent = false;
            m_outcomesCurrent = false;
            clearScan();
        }
        m_liveValues = values;
        m_fullRefresh = true;
        scheduleRefresh();
    });
}

void ProfileTable::scheduleRefresh()
{
    if (m_backend.foreground() && !m_waitingForForegroundSnapshot && !m_refreshTimer.isActive())
        m_refreshTimer.start();
}

void ProfileTable::clearScan()
{
    if (!m_provisional.isEmpty())
        m_fullRefresh = true;
    m_scan = 0;
    m_scanTotal = 0;
    m_generation.clear();
    m_scanPublishing = false;
    m_provisional.clear();
}

void ProfileTable::processEvent(const QString &name, const QVariantMap &event)
{
    const qint64 operation = event.value("operation").toLongLong();
    if (name == "operation") {
        const auto phase = event.value("phase").toString();
        if (phase == "scanning") {
            clearScan();
            m_scan = operation;
            m_scanTotal = event.value("total").toInt();
            m_generation = event.value("network_generation");
        } else if (m_scan && operation == m_scan) {
            const bool publishes = phase == "completed" ||
                (phase == "failed" && event.value("data").toMap().contains("coverage"));
            if (publishes) {
                m_scanPublishing = true;
            } else if (phase == "cancelled" || phase == "failed") {
                clearScan();
            }
        }
        if (phase == "scanning" || (m_scan && operation == m_scan) || phase == "cancelled" || phase == "failed")
            scheduleRefresh();
        return;
    }
    if (!m_backend.foreground() || name != "scan_progress" || !m_scan
            || operation != m_scan || m_scanPublishing
            || event.value("network_generation") != m_generation)
        return;

    const auto result = event.value("result").toMap();
    const QString profile = result.value("profile").toString();
    if (profile.isEmpty())
        return;
    const auto outcome = result.value("outcome").toString();
    const auto failure = result.value("failure").toMap();
    if (outcome == "failed" && failure.value("scope").toString() != "profile")
        return;
    m_provisional.insert(profile, result);
    m_dirtyRows.insert(profile);
    scheduleRefresh();
}

bool ProfileTable::Row::operator==(const Row &other) const
{
    return group == other.group && title == other.title && reason == other.reason
        && estimate == other.estimate && measurementTip == other.measurementTip
        && missing == other.missing && cells == other.cells && values == other.values;
}

int ProfileTable::rowCount(const QModelIndex &parent) const
{
    return parent.isValid() ? 0 : m_rows.size();
}

QVariant ProfileTable::data(const QModelIndex &index, int role) const
{
    if (!index.isValid() || index.row() >= m_rows.size())
        return {};
    const auto &row = m_rows.at(index.row());
    switch (role) {
    case Header: return row.header;
    case ProfileId: return row.header ? QString() : row.id;
    case GroupId: return row.group;
    case GroupName: return row.title;
    case Cells: return row.cells;
    case Reason: return row.reason;
    case Estimate: return row.estimate;
    case Missing: return row.missing;
    case MeasurementTip: return row.measurementTip;
    case RateValue: return row.values[Rate];
    case HeadersValue: return row.values[Headers];
    default: return {};
    }
}

QHash<int, QByteArray> ProfileTable::roleNames() const
{
    return {{Header, "groupHeader"}, {ProfileId, "profileId"}, {GroupId, "groupId"},
            {GroupName, "groupName"}, {Cells, "cells"}, {Reason, "coreReason"},
            {Estimate, "rankEstimate"}, {Missing, "missing"}, {MeasurementTip, "measurementTip"},
            {RateValue, "rateValue"}, {HeadersValue, "headersValue"}};
}

void ProfileTable::setGrouped(bool grouped)
{
    if (m_grouped == grouped)
        return;
    m_grouped = grouped;
    rebuild();
    emit groupedChanged();
}

void ProfileTable::cycleSort(int column)
{
    if (column < 0 || column >= ColumnCount)
        return;
    if (m_sortColumn != column) {
        m_sortColumn = column;
        m_sortDirection = 1;
    } else if (m_sortDirection == 1) {
        m_sortDirection = -1;
    } else {
        m_sortColumn = -1;
        m_sortDirection = 0;
    }
    rebuild();
    emit sortChanged();
}

void ProfileTable::filter(int column, const QString &text)
{
    if (column < 0 || column >= ColumnCount)
        return;
    m_filters[column] = text.trimmed();
    rebuild();
}

void ProfileTable::clearFilters()
{
    m_filters = {};
    rebuild();
}

QString ProfileTable::keyAt(int row) const
{
    return row >= 0 && row < m_rows.size() ? m_rows.at(row).key() : QString();
}

int ProfileTable::indexOf(const QString &key) const
{
    return m_indices.value(key, -1);
}

QString ProfileTable::groupAt(int row) const
{
    return row >= 0 && row < m_rows.size() ? m_rows.at(row).group : QString();
}

QString ProfileTable::profileAt(int row) const
{
    return row >= 0 && row < m_rows.size() && !m_rows.at(row).header
        ? m_rows.at(row).id : QString();
}

int ProfileTable::groupIndex(const QString &group) const
{
    return indexOf("group:" + group);
}

QVariantList ProfileTable::matching(const QString &group) const
{
    QVariantList result;
    for (const auto &row : m_rows)
        if (!row.header && (group.isEmpty() || row.group == group))
            result.append(row.id);
    return result;
}

QVariantList ProfileTable::range(const QString &first, const QString &last) const
{
    const int b = indexOf(last);
    if (b < 0)
        return {};
    const int a = qMax(0, indexOf(first));
    QVariantList result;
    for (int i = qMin(a, b); i <= qMax(a, b); ++i) {
        if (!m_rows.at(i).header)
            result.append(m_rows.at(i).id);
    }
    return result;
}

QVariantMap ProfileTable::profile(const QString &id) const
{
    return m_profiles.value(id);
}

int ProfileTable::nextProfile(int from, int direction) const
{
    if (direction != 1 && direction != -1)
        return -1;
    for (int i = from + direction; i >= 0 && i < m_rows.size(); i += direction) {
        if (!m_rows.at(i).header)
            return i;
    }
    return -1;
}

void ProfileTable::indexRows()
{
    m_indices.clear();
    m_indices.reserve(m_rows.size());
    m_groupEnds.clear();
    for (int i = 0; i < m_rows.size(); ++i) {
        const auto &row = m_rows.at(i);
        m_indices.insert(row.key(), i);
        m_groupEnds.insert(row.group, i + 1);
    }
}

ProfileTable::Row ProfileTable::makeRow(const QVariantMap &item, int number) const
{
    const auto active = m_backend.connection().value("active").toMap();
    const QString activeId = active.value("profile").toString();
    Row row;
    row.id = item.value("id").toString();
    row.group = item.value("group").toString();
    row.missing = item.value("missing").toBool();
    const auto adapter = item.value("adapter").toMap();
    const bool running = row.id == activeId;
    const QVariant core = running ? active.value("core") : adapter.value("core");
    row.reason = running ? active.value("adapter_reason").toString() : QString();
    if (row.reason.isEmpty()) {
        if (running && core != adapter.value("core"))
            row.reason = tr("This session is running %1. The next activation would use %2. %3")
                .arg(coreName(core), coreName(adapter.value("core")), adapter.value("reason").toString());
        else
            row.reason = adapter.value("reason").toString();
    }
    const auto rank = m_ranks.value(row.id);
    const auto committed = m_outcomes.value(row.id).toMap();
    const auto progress = m_provisional.value(row.id);
    const auto result = progress.isEmpty() ? committed : progress;
    const QString outcome = result.value("outcome").toString();
    QVariant rate = rank.value("mbps");
    QVariant headers;
    if (!rank.value("headers_us").isNull())
        headers = rank.value("headers_us").toDouble() / 1000.0;
    QVariant place = rank.value("place");
    QVariant estimate = rank.value("estimated_ms");
    if (outcome == "confirmed" && !progress.isEmpty()) {
        const auto sample = result.value("measurement").toMap();
        const auto body = sample.value("body_us").toDouble();
        if (body > 0) {
            rate = 8.0 * sample.value("bytes").toDouble() / body;
            headers = sample.value("headers_us").toDouble() / 1000.0;
            place.clear();
            estimate.clear();
            row.measurementTip = tr("Confirmed in the current scan. Site Rank updates when the scan is published.");
        }
    } else if (outcome == "screening" && !progress.isEmpty()) {
        const auto body = result.value("body_us").toDouble();
        if (body > 0 && rate.isNull()) {
            rate = 8.0 * result.value("bytes").toDouble() / body;
            headers = result.value("headers_us").toDouble() / 1000.0;
        }
        row.measurementTip = tr("Screening sample. A confirmed measurement requires a separate download.");
    } else if (outcome == "failed") {
        const auto failure = result.value("failure").toMap();
        if (failure.value("scope").toString() == "profile")
            row.measurementTip = Backend::failureText(failure);
    } else if (outcome == "deferred") {
        row.measurementTip = tr("Deferred by the scan");
    }
    if (headers.isNull() && running) {
        const auto health = active.value("health").toMap();
        const auto verified = health.value("result").toMap().value("headers_us");
        if (health.value("state").toString() == "connected" && !verified.isNull())
            headers = verified.toDouble() / 1000.0;
    }
    if (row.measurementTip.isEmpty() && rate.isNull() && headers.isNull())
        row.measurementTip = tr("No measurement on this network");
    row.values = {number, item.value("protocol"), coreName(core), item.value("name"),
                  rate, headers, place, item.value("rx"), item.value("tx")};
    if (running) {
        row.values[Rx] = addTraffic(row.values[Rx], active.value("rx"));
        row.values[Tx] = addTraffic(row.values[Tx], active.value("tx"));
    }
    const bool provisional = outcome == "screening" && !progress.isEmpty() && rank.isEmpty();
    const QString prefix = provisional && !rate.isNull() ? "~" : "";
    row.cells = {QString::number(number), row.values[Type], row.values[Core], row.values[Name],
                 prefix + displayNumber(rate, 2, tr(" Mbps")),
                 prefix + displayNumber(headers, 1, tr(" ms")),
                 displayRank(place), displayBytes(row.values[Rx], true), displayBytes(row.values[Tx], true)};
    if (!estimate.isNull())
        row.estimate = tr("Estimated page load: %1 ms").arg(displayNumber(estimate, 0));

    return row;
}

bool ProfileTable::matches(const Row &row) const
{
    for (int i = 0; i < ColumnCount; ++i) {
        if (m_filters[i].isEmpty())
            continue;
        auto text = row.cells.at(i).toString();
        // Zero traffic is hidden in the table but remains searchable.
        if (i >= Rx && text.isEmpty())
            text = displayBytes(row.values[i]);
        if (!text.contains(m_filters[i], Qt::CaseInsensitive))
            return false;
    }
    return true;
}

bool ProfileTable::orderedBefore(const Row &a, const Row &b) const
{
    if (m_sortDirection == 0)
        return a.values[Number].toInt() < b.values[Number].toInt();
    const int column = m_sortColumn;
    const auto &left = a.values[column];
    const auto &right = b.values[column];
    if (left.isNull() != right.isNull())
        return !left.isNull();
    int order = 0;
    if (!left.isNull()) {
        if (column == Rx || column == Tx) {
            const auto first = left.toULongLong();
            const auto second = right.toULongLong();
            order = (first > second) - (first < second);
        } else if (isNumeric(column)) {
            const double first = left.toDouble();
            const double second = right.toDouble();
            order = (first > second) - (first < second);
        } else {
            order = QString::localeAwareCompare(left.toString(), right.toString());
        }
    }
    if (order == 0)
        return a.values[Number].toInt() < b.values[Number].toInt();
    return m_sortDirection == 1 ? order < 0 : order > 0;
}

void ProfileTable::moveRow(int from, int destination)
{
    if (from == destination || from + 1 == destination)
        return;
    if (!beginMoveRows({}, from, from, {}, destination))
        return;
    const int to = from < destination ? destination - 1 : destination;
    m_rows.move(from, to);
    for (int j = qMin(from, to); j <= qMax(from, to); ++j)
        m_indices.insert(m_rows.at(j).key(), j);
    endMoveRows();
}

bool ProfileTable::updateMeasurements()
{
    // A measurement can add or remove a filtered row. Rebuild that view from
    // stored order when there is no visible row to update in place.
    const bool measurementFilter = !m_filters[Rate].isEmpty() || !m_filters[Headers].isEmpty()
        || !m_filters[Rank].isEmpty();
    if (measurementFilter && !m_dirtyRows.isEmpty())
        return false;

    bool moved = false;
    for (const auto &id : std::as_const(m_dirtyRows)) {
        const int from = indexOf(id);
        if (from < 0)
            continue;
        const auto &before = m_rows.at(from);
        auto row = makeRow(m_profiles.value(id), before.values[Number].toInt());
        if (row == before)
            continue;

        int target = from;
        if (m_sortColumn >= 0 && row.values[m_sortColumn] != before.values[m_sortColumn]) {
            const int start = m_grouped ? groupIndex(row.group) + 1 : 0;
            const int end = m_grouped ? m_groupEnds.value(row.group) : m_rows.size();
            const auto first = m_rows.cbegin();
            if (orderedBefore(row, before))
                target = std::lower_bound(first + start, first + from, row,
                    [this](const Row &a, const Row &b) { return orderedBefore(a, b); }) - first;
            else
                target = std::lower_bound(first + from + 1, first + end, row,
                    [this](const Row &a, const Row &b) { return orderedBefore(a, b); }) - first;
            if (target != from && target != from + 1) {
                if (!moved)
                    emit orderAboutToChange();
                moved = true;
                moveRow(from, target);
            }
        }
        const int index = indexOf(id);
        m_rows[index] = std::move(row);
        emit dataChanged(this->index(index), this->index(index));
    }
    m_dirtyRows.clear();
    if (moved)
        emit orderChanged();
    return true;
}

void ProfileTable::rebuild()
{
    if (!m_backend.foreground() || m_waitingForForegroundSnapshot)
        return;
    m_fullRefresh = false;
    m_dirtyRows.clear();
    const auto state = m_backend.state();
    QList<Row> rows;
    QHash<QString, QList<Row>> byGroup;
    const auto profiles = state.value("profiles").toList();
    m_ranks.clear();
    if (m_ranksCurrent) {
        const auto confirmed = state.value("ranks").toList();
        m_ranks.reserve(confirmed.size());
        for (const auto &item : confirmed) {
            const auto rank = item.toMap();
            m_ranks.insert(rank.value("profile").toString(), rank);
        }
    }
    m_outcomes = m_outcomesCurrent ? state.value("scan_outcomes").toMap() : QVariantMap();
    rows.reserve(profiles.size());
    m_profiles.clear();
    m_profiles.reserve(profiles.size());
    int number = 0;
    for (const auto &value : profiles) {
        const auto item = value.toMap();
        auto row = makeRow(item, ++number);
        m_profiles.insert(row.id, item);
        if (!matches(row))
            continue;
        if (m_grouped)
            byGroup[row.group].append(std::move(row));
        else
            rows.append(std::move(row));
    }


    const auto sort = [this](QList<Row> &items) {
        if (m_sortDirection != 0)
            std::sort(items.begin(), items.end(), [this](const Row &a, const Row &b) {
                return orderedBefore(a, b);
            });
    };
    if (m_grouped) {
        const auto groups = state.value("groups").toList();
        for (const auto &value : groups) {
            const auto group = value.toMap();
            Row header;
            header.header = true;
            header.id = header.group = group.value("id").toString();
            header.title = group.value("name").toString();
            auto items = byGroup.take(header.group);
            sort(items);
            rows.append(std::move(header));
            rows.append(std::move(items));
        }
    } else {
        sort(rows);
    }

    const bool sameOrder = rows.size() == m_rows.size()
        && std::equal(rows.cbegin(), rows.cend(), m_rows.cbegin(), [](const Row &a, const Row &b) {
            return a.header == b.header && a.id == b.id;
        });
    if (!sameOrder) {
        emit orderAboutToChange();
        beginResetModel();
        m_rows.swap(rows);
        indexRows();
        endResetModel();
        emit orderChanged();
        return;
    }

    m_rows.swap(rows);
    for (int i = 0; i < m_rows.size();) {
        if (m_rows.at(i) == rows.at(i)) {
            ++i;
            continue;
        }
        const int start = i++;
        while (i < m_rows.size() && !(m_rows.at(i) == rows.at(i)))
            ++i;
        emit dataChanged(index(start), index(i - 1));
    }
}
