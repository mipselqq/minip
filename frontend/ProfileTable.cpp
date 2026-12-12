#include "ProfileTable.h"
#include "Backend.h"

#include <QLocale>
#include <QtMath>
#include <algorithm>
#include <limits>
#include <utility>

namespace {
enum Role { Header = Qt::UserRole + 1, ProfileId, GroupId, GroupName, Cells, Reason, Estimate, Missing, MeasurementTip, RateValue, HeadersValue };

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

QHash<QString, QVariantMap> rankRows(const QVariant &value)
{
    const auto list = value.toList();
    QHash<QString, QVariantMap> ranks;
    ranks.reserve(list.size());
    for (const auto &item : list) {
        const auto rank = item.toMap();
        ranks.insert(rank.value("profile").toString(), rank);
    }
    return ranks;
}

template<typename Rows>
void markChangedRows(const Rows &before, const Rows &after, QSet<QString> &dirty)
{
    for (auto it = after.cbegin(); it != after.cend(); ++it)
        if (before.value(it.key()) != it.value())
            dirty.insert(it.key());
    for (auto it = before.cbegin(); it != before.cend(); ++it)
        if (!after.contains(it.key()))
            dirty.insert(it.key());
}
}

ProfileTable::ProfileTable(Backend &backend, QObject *parent)
    : QAbstractListModel(parent), m_backend(backend)
{
    m_rankDeadline.setSingleShot(true);
    m_rankDeadline.setInterval(250);
    connect(&m_rankDeadline, &QTimer::timeout, this, &ProfileTable::requestRanks);
    m_refreshTimer.setSingleShot(true);
    m_refreshTimer.setInterval(80);
    connect(&m_refreshTimer, &QTimer::timeout, this, [this] {
        if (m_fullRefresh)
            rebuild();
        else
            updateMeasurements();
    });
    connect(&backend, &Backend::foregroundChanged, this, [this] {
        if (!m_backend.foreground()) {
            m_refreshTimer.stop();
            m_waitingForForegroundSnapshot = true;
            resetRankFetch();
        }
    });
    connect(&backend, &Backend::stateChanged, this, [this] {
        if (!m_backend.foreground())
            return;
        m_waitingForForegroundSnapshot = false;
        m_refreshTimer.stop();
        const auto state = m_backend.state();
        const bool restoring = m_restoreLayout;
        if (restoring) {
            // Build rows once with the saved filters, grouping and sort already in place.
            const auto ui = state.value("ui").toMap();
            setFilters(ui.value("filters").toMap());
            setGrouped(ui.value("grouped").toBool());
            setSort(ui.value("sort_column", -1).toInt(), ui.value("sort_direction").toInt());
            m_restoreLayout = false;
            m_fullRefresh = true;
        }
        const bool publishing = m_scanPublishing;
        if (publishing)
            clearScan();
        restoreRanks(state);
        for (const auto &profile : state.value("scan_cleared").toList())
            m_provisional.remove(profile.toString());
        const auto outcomes = state.value("scan_outcomes").toMap();
        const auto profiles = state.value("profiles").toList();
        const auto groups = state.value("groups").toList();
        if (publishing && !m_fullRefresh && profiles == m_snapshotProfiles && groups == m_snapshotGroups) {
            markChangedRows(m_outcomes, outcomes, m_dirtyRows);
            m_outcomes = outcomes;
            updateMeasurements();
        } else {
            m_outcomes = outcomes;
            m_snapshotProfiles = profiles;
            m_snapshotGroups = groups;
            rebuild();
        }
        if (restoring)
            emit layoutRestored();
    });
    connect(&backend, &Backend::reply, this, [this](int id, const QString &command, bool ok,
                                                   const QVariant &data, const QVariantMap &) {
        if (ok && command == "import")
            m_restoreLayout = true;
        if (!m_rankRequest || m_rankRequest != id)
            return;
        m_rankRequest = 0;
        const auto rank = data.toMap();
        if (ok && rank.value("operation").toLongLong() == m_scan
                && rank.value("network_generation") == m_generation
                && rank.value("revision").toLongLong() >= m_rankRevision) {
            m_rankRevision = rank.value("revision").toLongLong();
            replaceRanks(rankRows(rank.value("ranks")));
            scheduleRefresh();
        }
    });
    connect(&backend, &Backend::eventReceived, this, &ProfileTable::processEvent);
    connect(&backend, &Backend::connectionChanged, this, [this] {
        const auto connection = m_backend.connection();
        if (connection.isEmpty())
            m_latestScan = 0;
        const auto active = connection.value("active").toMap();
        const QVariant network = connection.value("network");
        const QVariantList values = {network, active.value("profile"), active.value("core"),
                                     active.value("rx"), active.value("tx"),
                                     active.value("health").toMap().value("result").toMap().value("headers_us")};
        if (m_liveValues == values)
            return;
        const bool changedNetwork = m_liveValues.value(0) != network;
        if (changedNetwork || connection.isEmpty()) {
            m_committedRanks.clear();
            m_outcomes.clear();
            clearScan();
            m_ranks.clear();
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
    for (auto it = m_provisional.cbegin(); it != m_provisional.cend(); ++it)
        m_dirtyRows.insert(it.key());
    m_provisional.clear();
    replaceRanks(m_committedRanks);
    m_scan = 0;
    m_generation.clear();
    m_scanPublishing = false;
    m_rankRevision = 0;
    resetRankFetch();
}

void ProfileTable::resetRankFetch()
{
    m_rankDeadline.stop();
    m_rankParts.clear();
    m_rankRequest = 0;
}

void ProfileTable::replaceRanks(QHash<QString, QVariantMap> ranks)
{
    markChangedRows(m_ranks, ranks, m_dirtyRows);
    m_ranks = std::move(ranks);
}

void ProfileTable::restoreRanks(const QVariantMap &state)
{
    m_committedRanks = rankRows(state.value("ranks"));
    if (!state.contains("scan")) {
        if (!m_scan)
            replaceRanks(m_committedRanks);
        return;
    }
    const auto operation = state.value("scan").toLongLong();
    if (operation != m_scan)
        clearScan();
    if (!operation) {
        replaceRanks(m_committedRanks);
        return;
    }
    m_scan = operation;
    m_latestScan = qMax(m_latestScan, operation);
    m_generation = m_backend.connection().value("network").toMap().value("generation");
    m_rankRevision = state.value("scan_rank_revision").toLongLong();
    resetRankFetch();
    replaceRanks(state.value("scan_ranks").isNull() ? m_committedRanks : rankRows(state.value("scan_ranks")));
}

void ProfileTable::requestRanks()
{
    m_rankDeadline.stop();
    m_rankParts.clear();
    if (m_scan && !m_scanPublishing && m_backend.foreground() && !m_rankRequest)
        m_rankRequest = m_backend.request("scan_ranks",
            {{"operation", m_scan}, {"network_generation", m_generation}});
}

void ProfileTable::receiveRanks(const QVariantMap &event)
{
    const auto revision = event.value("revision").toLongLong();
    if (m_rankRequest || revision <= m_rankRevision)
        return;
    if (revision != m_rankRevision + 1 || event.value("offset").toLongLong() != m_rankParts.size()) {
        requestRanks();
        return;
    }
    m_rankParts.append(event.value("changes").toList());
    if (!event.value("last").toBool()) {
        m_rankDeadline.start();
        return;
    }

    m_rankDeadline.stop();
    for (const auto &item : std::as_const(m_rankParts)) {
        const auto rank = item.toMap();
        const auto id = rank.value("profile").toString();
        if (rank.contains("place"))
            m_ranks.insert(id, rank);
        else
            m_ranks.remove(id);
        m_dirtyRows.insert(id);
    }
    m_rankParts.clear();
    m_rankRevision = revision;
    scheduleRefresh();
}

void ProfileTable::processEvent(const QString &name, const QVariantMap &event)
{
    const qint64 operation = event.value("operation").toLongLong();
    if (name == "operation") {
        const auto phase = event.value("phase").toString();
        const auto generation = event.value("network_generation");
        if (phase == "scanning") {
            const auto network = m_backend.connection().value("network").toMap().value("generation");
            if (operation <= m_latestScan || (network.isValid() && generation != network))
                return;
            clearScan();
            m_latestScan = m_scan = operation;
            m_generation = generation;
            scheduleRefresh();
        } else if (m_scan && operation == m_scan && (!generation.isValid() || generation == m_generation)) {
            const bool publishes = phase == "completed" ||
                (phase == "failed" && event.value("data").toMap().contains("coverage"));
            if (publishes) {
                m_scanPublishing = true;
                resetRankFetch();
            } else if (phase == "cancelled" || phase == "failed") {
                clearScan();
            }
            scheduleRefresh();
        }
        return;
    }
    if (!m_backend.foreground() || m_waitingForForegroundSnapshot || !m_scan
            || operation != m_scan || m_scanPublishing
            || event.value("network_generation") != m_generation)
        return;
    if (name == "scan_ranks") {
        receiveRanks(event);
        return;
    }
    if (name == "scan_metrics" && event.value("rank_revision").toLongLong() > m_rankRevision)
        requestRanks();
    if (name != "scan_progress")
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
    if (m_sortColumn != column)
        setSort(column, 1);
    else if (m_sortDirection == 1)
        setSort(column, -1);
    else
        setSort(-1, 0);
}

void ProfileTable::setSort(int column, int direction)
{
    if (column < 0 || column >= ColumnCount || (direction != 1 && direction != -1)) {
        column = -1;
        direction = 0;
    }
    if (m_sortColumn == column && m_sortDirection == direction)
        return;
    m_sortColumn = column;
    m_sortDirection = direction;
    rebuild();
    emit sortChanged();
}

void ProfileTable::filter(int column, const QString &text)
{
    if (column < 0 || column >= ColumnCount)
        return;
    auto rules = activeFilters();
    rules.insert(QString::number(column), text);
    setFilters(rules);
}

QVariantMap ProfileTable::activeFilters() const
{
    QVariantMap rules;
    for (int column = 0; column < ColumnCount; ++column) {
        if (!m_filters[column].terms.isEmpty())
            rules.insert(QString::number(column), m_filters[column].rule);
    }
    return rules;
}

ProfileTable::Filter ProfileTable::parseFilter(QString rule)
{
    Filter filter;
    const auto appendTerm = [&filter](QStringView term) {
        term = term.trimmed();
        const bool negated = term.startsWith(u'!');
        if (negated)
            term = term.sliced(1).trimmed();
        if (term.size() >= 2 && term.startsWith(u'"') && term.endsWith(u'"'))
            term = term.sliced(1, term.size() - 2);
        if (!term.isEmpty())
            filter.terms.append({term.toString(), negated});
    };

    const QStringView text(rule);
    qsizetype start = 0;
    bool quoted = false;
    for (qsizetype i = 0; i < text.size(); ++i) {
        if (text[i] == u'"') {
            quoted = !quoted;
        } else if (text[i] == u'&' && !quoted) {
            appendTerm(text.sliced(start, i - start));
            start = i + 1;
        }
    }
    // Keep complete terms active while the user is typing a quoted term.
    if (!quoted)
        appendTerm(text.sliced(start));
    if (!filter.terms.isEmpty())
        filter.rule = std::move(rule);
    return filter;
}

void ProfileTable::setFilters(const QVariantMap &rules)
{
    bool changed = false;
    for (int column = 0; column < ColumnCount; ++column) {
        const auto value = rules.value(QString::number(column));
        auto rule = value.metaType().id() == QMetaType::QString ? value.toString().trimmed() : QString();
        auto &filter = m_filters[column];
        if (rule == filter.rule)
            continue;
        auto parsed = parseFilter(std::move(rule));
        if (parsed.rule != filter.rule) {
            filter = std::move(parsed);
            changed = true;
        }
    }
    if (!changed)
        return;
    rebuild();
    emit filtersChanged();
}

void ProfileTable::clearFilters()
{
    setFilters({});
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
    const auto profile = m_profiles.constFind(id);
    return profile == m_profiles.cend() ? QVariantMap{} : profile->data;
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
    for (int i = 0; i < m_rows.size(); ++i) {
        const auto &row = m_rows.at(i);
        m_indices.insert(row.key(), i);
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
    row.reason = adapter.value("reason").toString();
    const auto coreName = m_backend.coreName(core.toString());
    if (running && core != adapter.value("core"))
        row.reason = tr("This session is running %1. The next activation would use %2. %3")
            .arg(coreName, m_backend.coreName(adapter.value("core").toString()), row.reason);
    const auto rank = m_ranks.value(row.id);
    const auto committed = m_outcomes.value(row.id).toMap();
    const auto progress = m_provisional.value(row.id);
    const auto result = progress.isEmpty() ? committed : progress;
    const QString outcome = result.value("outcome").toString();
    QVariant rate = rank.value("mbps");
    QVariant headers;
    if (!rank.value("headers_us").isNull())
        headers = rank.value("headers_us").toDouble() / 1000.0;
    const auto place = rank.value("place");
    const auto estimate = rank.value("estimated_ms");
    if (outcome == "screening" && !progress.isEmpty()) {
        const auto body = result.value("body_us").toDouble();
        if (body > 0 && rate.isNull()) {
            rate = 8.0 * result.value("bytes").toDouble() / body;
            headers = result.value("headers_us").toDouble() / 1000.0;
        }
        row.measurementTip = tr("Screening sample. A confirmed measurement requires a separate download.");
    } else if (outcome == "probed") {
        headers = result.value("headers_us").toDouble() / 1000.0;
        row.measurementTip = tr("Time to response headers from a connection test.");
    } else if (outcome == "failed" || outcome == "probe_failed") {
        const auto failure = result.value("failure").toMap();
        if (failure.value("scope").toString() == "profile")
            row.measurementTip = Backend::failureText(failure);
    } else if (outcome == "deferred") {
        row.measurementTip = result.value("stage").isNull()
            ? tr("Deferred by the scan") : tr("Skipped after reaching an adaptive deadline");
    }
    if (headers.isNull() && running) {
        const auto health = active.value("health").toMap();
        const auto verified = health.value("result").toMap().value("headers_us");
        if (health.value("state").toString() == "connected" && !verified.isNull())
            headers = verified.toDouble() / 1000.0;
    }
    row.values = {number, item.value("protocol"), coreName, item.value("name"),
                  headers, rate, place, item.value("rx"), item.value("tx")};
    if (running) {
        row.values[Rx] = addTraffic(row.values[Rx], active.value("rx"));
        row.values[Tx] = addTraffic(row.values[Tx], active.value("tx"));
    }
    const bool provisional = outcome == "screening" && !progress.isEmpty() && rank.isEmpty();
    const QString prefix = provisional && !rate.isNull() ? "~" : "";
    row.cells = {QString::number(number), row.values[Type], row.values[Core], row.values[Name],
                 prefix + displayNumber(headers, 1, tr(" ms")),
                 prefix + displayNumber(rate, 2, tr(" Mbps")),
                 displayRank(place), displayBytes(row.values[Rx], true), displayBytes(row.values[Tx], true)};
    if (!estimate.isNull())
        row.estimate = tr("Estimated page load: %1 ms").arg(displayNumber(estimate, 0));

    return row;
}

bool ProfileTable::matches(const Row &row) const
{
    for (int i = 0; i < ColumnCount; ++i) {
        const auto &terms = m_filters[i].terms;
        if (terms.isEmpty())
            continue;
        auto text = row.cells.at(i).toString();
        // Zero traffic is hidden in the table but remains searchable.
        if (i >= Rx && text.isEmpty())
            text = displayBytes(row.values[i]);
        for (const auto &term : terms) {
            if (text.contains(term.text, Qt::CaseInsensitive) == term.negated)
                return false;
        }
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

bool ProfileTable::rowOrderedBefore(const Row &a, const Row &b) const
{
    if (m_grouped) {
        if (a.group != b.group)
            return m_groupOrder.value(a.group) < m_groupOrder.value(b.group);
        if (a.header || b.header)
            return a.header && !b.header;
    }
    return orderedBefore(a, b);
}

void ProfileTable::moveMeasurement(const QString &id)
{
    const int from = indexOf(id);
    const auto first = m_rows.cbegin();
    const auto &row = m_rows.at(from);
    const auto compare = [this](const Row &a, const Row &b) { return rowOrderedBefore(a, b); };
    int destination = std::lower_bound(first, first + from, row, compare) - first;
    if (destination == from)
        destination = std::lower_bound(first + from + 1, m_rows.cend(), row, compare) - first;
    if (!beginMoveRows({}, from, from, {}, destination))
        return;
    const int to = destination > from ? destination - 1 : destination;
    m_rows.move(from, to);
    for (int i = qMin(from, to); i <= qMax(from, to); ++i)
        m_indices.insert(m_rows.at(i).key(), i);
    endMoveRows();
}

void ProfileTable::reorderMeasurements(const QSet<QString> &sortKeysChanged)
{
    if (sortKeysChanged.size() == 1) {
        moveMeasurement(*sortKeysChanged.cbegin());
        return;
    }
    // The rows with unchanged sort keys already form a sorted subsequence.
    QList<Row> sorted = m_rows;
    const auto changed = std::stable_partition(sorted.begin(), sorted.end(), [&](const Row &row) {
        return row.header || !sortKeysChanged.contains(row.id);
    });
    const auto compare = [this](const Row &a, const Row &b) { return rowOrderedBefore(a, b); };
    std::sort(changed, sorted.end(), compare);
    std::inplace_merge(sorted.begin(), changed, sorted.end(), compare);
    emit layoutAboutToBeChanged({}, VerticalSortHint);
    const auto before = persistentIndexList();
    QStringList keys;
    keys.reserve(before.size());
    for (const auto &index : before)
        keys.append(keyAt(index.row()));
    m_rows.swap(sorted);
    indexRows();
    QModelIndexList after;
    after.reserve(keys.size());
    for (const auto &key : keys)
        after.append(index(indexOf(key)));
    changePersistentIndexList(before, after);
    emit layoutChanged({}, VerticalSortHint);
}

void ProfileTable::updateMeasurements()
{
    if (m_dirtyRows.isEmpty())
        return;
    QList<Row> additions;
    QList<int> removals;
    QSet<QString> groupsReceivingRows;
    QSet<QString> changed;
    QSet<QString> sortKeysChanged;
    for (const auto &id : std::as_const(m_dirtyRows)) {
        const auto profile = m_profiles.constFind(id);
        if (profile == m_profiles.cend())
            continue;
        const int from = indexOf(id);
        auto row = makeRow(profile->data, profile->number);
        if (!matches(row)) {
            if (from >= 0)
                removals.append(from);
        } else if (from < 0) {
            if (m_grouped)
                groupsReceivingRows.insert(row.group);
            additions.append(std::move(row));
        } else if (!(row == m_rows.at(from))) {
            if (m_sortColumn >= 0 && row.values[m_sortColumn] != m_rows.at(from).values[m_sortColumn])
                sortKeysChanged.insert(id);
            m_rows[from] = std::move(row);
            changed.insert(id);
        }
    }
    m_dirtyRows.clear();
    const auto compare = [this](const Row &a, const Row &b) { return rowOrderedBefore(a, b); };
    const bool reorder = !sortKeysChanged.isEmpty() && !std::is_sorted(m_rows.cbegin(), m_rows.cend(), compare);
    const bool orderChanges = reorder || !removals.isEmpty() || !additions.isEmpty();
    if (orderChanges)
        emit orderAboutToChange();
    std::sort(removals.begin(), removals.end());
    while (!removals.isEmpty()) {
        const int end = removals.takeLast();
        int start = end;
        while (!removals.isEmpty() && removals.last() == start - 1)
            start = removals.takeLast();
        if (m_grouped && start > 0 && m_rows.at(start - 1).header
                && (end + 1 == m_rows.size() || m_rows.at(end + 1).header)
                && !groupsReceivingRows.contains(m_rows.at(start).group))
            --start;
        beginRemoveRows({}, start, end);
        m_rows.remove(start, end - start + 1);
        indexRows();
        endRemoveRows();
    }
    if (reorder && !std::is_sorted(m_rows.cbegin(), m_rows.cend(), compare))
        reorderMeasurements(sortKeysChanged);
    for (auto &row : additions) {
        const int at = std::lower_bound(m_rows.cbegin(), m_rows.cend(), row, compare) - m_rows.cbegin();
        const bool needsHeader = m_grouped && groupIndex(row.group) < 0;
        const int profileIndex = needsHeader ? at + 1 : at;
        beginInsertRows({}, at, profileIndex);
        if (needsHeader)
            m_rows.insert(at, makeGroupHeader(m_snapshotGroups.at(m_groupOrder.value(row.group)).toMap()));
        m_rows.insert(profileIndex, std::move(row));
        indexRows();
        endInsertRows();
    }
    QList<int> indices;
    indices.reserve(changed.size());
    for (const auto &id : std::as_const(changed))
        indices.append(indexOf(id));
    std::sort(indices.begin(), indices.end());
    for (qsizetype i = 0; i < indices.size();) {
        const int start = indices.at(i++);
        int end = start;
        while (i < indices.size() && indices.at(i) == end + 1)
            end = indices.at(i++);
        emit dataChanged(index(start), index(end), {Cells, Estimate, MeasurementTip, RateValue, HeadersValue});
    }
    if (orderChanges)
        emit orderChanged();
}

ProfileTable::Row ProfileTable::makeGroupHeader(const QVariantMap &group)
{
    Row header;
    header.header = true;
    header.id = header.group = group.value("id").toString();
    header.title = group.value("name").toString();
    return header;
}

void ProfileTable::rebuild()
{
    if (m_restoreLayout || !m_backend.foreground() || m_waitingForForegroundSnapshot)
        return;
    m_fullRefresh = false;
    m_dirtyRows.clear();
    m_groupOrder.clear();
    QList<Row> rows;
    QHash<QString, QList<Row>> byGroup;
    const auto &profiles = m_snapshotProfiles;
    rows.reserve(profiles.size());
    m_profiles.clear();
    m_profiles.reserve(profiles.size());
    int number = 0;
    for (const auto &value : profiles) {
        const auto item = value.toMap();
        auto row = makeRow(item, ++number);
        m_profiles.insert(row.id, Profile{item, number});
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
        const bool filtering = std::any_of(m_filters.cbegin(), m_filters.cend(),
                                           [](const Filter &filter) { return !filter.terms.isEmpty(); });
        for (int i = 0; i < m_snapshotGroups.size(); ++i) {
            auto header = makeGroupHeader(m_snapshotGroups.at(i).toMap());
            m_groupOrder.insert(header.group, i);
            auto items = byGroup.take(header.group);
            if (filtering && items.isEmpty())
                continue;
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
