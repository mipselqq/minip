#include "ProfileTable.h"
#include "Backend.h"

#include <QLocale>
#include <QtMath>
#include <algorithm>

namespace {
enum Role { Header = Qt::UserRole + 1, ProfileId, GroupId, GroupName, Cells, Reason, Estimate, Missing };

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

QString displayBytes(const QVariant &value)
{
    if (value.isNull())
        return {};
    return QLocale().formattedDataSize(value.toLongLong());
}

bool isNumeric(int column)
{
    return column == 0 || column >= 4;
}
}

ProfileTable::ProfileTable(Backend &backend, QObject *parent)
    : QAbstractListModel(parent), m_backend(backend)
{
    connect(&backend, &Backend::stateChanged, this, &ProfileTable::rebuild);
    connect(&backend, &Backend::connectionChanged, this, [this] {
        const auto active = m_backend.connection().value("active").toMap();
        const auto id = active.value("profile").toString();
        const auto core = active.value("core").toString();
        const auto reason = active.value("adapter_reason").toString();
        const auto network = m_backend.connection().value("network");
        // Health changes are painted by the visible delegates directly.
        const QVariantList adapter = {id, core, reason, network};
        if (property("_activeAdapter").toList() != adapter) {
            setProperty("_activeAdapter", adapter);
            rebuild();
        }
    });
}

bool ProfileTable::Row::operator==(const Row &other) const
{
    return group == other.group && title == other.title && reason == other.reason
        && estimate == other.estimate && missing == other.missing && cells == other.cells;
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
    default: return {};
    }
}

QHash<int, QByteArray> ProfileTable::roleNames() const
{
    return {{Header, "groupHeader"}, {ProfileId, "profileId"}, {GroupId, "groupId"},
            {GroupName, "groupName"}, {Cells, "cells"}, {Reason, "coreReason"},
            {Estimate, "rankEstimate"}, {Missing, "missing"}};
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

void ProfileTable::rebuild()
{
    const auto state = m_backend.state();
    const auto connection = m_backend.connection();
    const auto active = connection.value("active").toMap();
    const QString activeId = active.value("profile").toString();
    QList<Row> rows;
    QHash<QString, QList<Row>> byGroup;
    const auto profiles = state.value("profiles").toList();
    rows.reserve(profiles.size());
    m_profiles.clear();
    m_profiles.reserve(profiles.size());
    int number = 0;
    for (const auto &value : profiles) {
        const auto item = value.toMap();
        Row row;
        row.id = item.value("id").toString();
        row.group = item.value("group").toString();
        row.missing = item.value("missing").toBool();
        m_profiles.insert(row.id, item);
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
        row.values = {++number, item.value("protocol"), coreName(core), item.value("name"),
                      item.value("rx_mbps"), item.value("connection_ms"), item.value("site_rank"),
                      item.value("rx"), item.value("tx")};
        if (running) {
            if (!active.value("rx").isNull())
                row.values[Rx] = active.value("rx");
            if (!active.value("tx").isNull())
                row.values[Tx] = active.value("tx");
        }
        row.cells = {QString::number(number), row.values[Type], row.values[Core], row.values[Name],
                     displayNumber(row.values[Rate], 2, tr(" Mbps")),
                     displayNumber(row.values[Headers], 1, tr(" ms")),
                     displayRank(row.values[Rank]), displayBytes(row.values[Rx]), displayBytes(row.values[Tx])};
        if (!item.value("estimated_ms").isNull())
            row.estimate = tr("Estimated page load: %1 ms").arg(displayNumber(item.value("estimated_ms"), 0));

        bool matches = true;
        for (int i = 0; i < ColumnCount; ++i) {
            if (!m_filters[i].isEmpty() && !row.cells.at(i).toString().contains(m_filters[i], Qt::CaseInsensitive)) {
                matches = false;
                break;
            }
        }
        if (!matches)
            continue;
        if (m_grouped)
            byGroup[row.group].append(std::move(row));
        else
            rows.append(std::move(row));
    }

    const auto sort = [this](QList<Row> &items) {
        if (m_sortDirection == 0)
            return;
        const int column = m_sortColumn;
        const bool ascending = m_sortDirection == 1;
        std::stable_sort(items.begin(), items.end(), [column, ascending](const Row &a, const Row &b) {
            const auto &left = a.values[column];
            const auto &right = b.values[column];
            if (left.isNull() || right.isNull())
                return !left.isNull() && right.isNull();
            if (column == Rx || column == Tx)
                return ascending ? left.toULongLong() < right.toULongLong()
                                 : left.toULongLong() > right.toULongLong();
            if (isNumeric(column))
                return ascending ? left.toDouble() < right.toDouble() : left.toDouble() > right.toDouble();
            const int order = QString::localeAwareCompare(left.toString(), right.toString());
            return ascending ? order < 0 : order > 0;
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
        m_indices.clear();
        m_indices.reserve(m_rows.size());
        for (int i = 0; i < m_rows.size(); ++i)
            m_indices.insert(m_rows.at(i).key(), i);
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
