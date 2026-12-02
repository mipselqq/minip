#include "LogModel.h"

#include <QDateTime>
#include <QRegularExpression>

namespace {
constexpr int capacity = 512;
}

LogFilterModel::LogFilterModel()
{
    setFilterRole(LogModel::SeverityRole);
    selectSeverity("error");
}

void LogFilterModel::selectSeverity(const QString &severity)
{
    if (severity.isEmpty())
        setFilterRegularExpression(QString());
    else if (severity == "error")
        setFilterRegularExpression(QStringLiteral("^(error|fatal)$"));
    else if (severity == "unknown")
        setFilterRegularExpression(QStringLiteral("^(unknown)?$"));
    else
        setFilterRegularExpression(QStringLiteral("^%1$").arg(QRegularExpression::escape(severity)));
}

qint64 LogFilterModel::keyAt(int row) const
{
    const auto source = mapToSource(index(row, 0));
    return source.isValid() ? static_cast<const LogModel *>(sourceModel())->keyAt(source.row()) : 0;
}

int LogFilterModel::indexOf(qint64 key) const
{
    const int row = static_cast<const LogModel *>(sourceModel())->indexOf(key);
    return row >= 0 ? mapFromSource(sourceModel()->index(row, 0)).row() : -1;
}

LogModel::LogModel()
{
    m_filtered.setSourceModel(this);
    connect(this, &QAbstractItemModel::modelReset, this, &LogModel::hasEntriesChanged);
    connect(this, &QAbstractItemModel::rowsInserted, this, &LogModel::hasEntriesChanged);
    connect(this, &QAbstractItemModel::rowsRemoved, this, &LogModel::hasEntriesChanged);
}

int LogModel::rowCount(const QModelIndex &parent) const
{
    return m_present && !parent.isValid() ? m_entries.size() : 0;
}

QVariant LogModel::data(const QModelIndex &index, int role) const
{
    if (!index.isValid() || index.row() >= rowCount())
        return {};
    const auto &entry = m_entries.at(index.row());
    if (role == EntryRole)
        return entry;
    if (role == SeverityRole)
        return entry.value("severity");
    return {};
}

QHash<int, QByteArray> LogModel::roleNames() const
{
    return {{EntryRole, "entry"}, {SeverityRole, "severity"}};
}

qint64 LogModel::keyAt(int row) const
{
    return row >= 0 && row < rowCount() ? m_entries.at(row).value("key").toLongLong() : 0;
}

int LogModel::indexOf(qint64 key) const
{
    for (int i = 0; i < rowCount(); ++i)
        if (keyAt(i) == key)
            return i;
    return -1;
}

void LogModel::setPresent(bool present)
{
    if (m_present == present)
        return;

    beginResetModel();
    m_present = present;
    endResetModel();
    emit evictedChanged();
}

void LogModel::removeOldest(int count)
{
    if (count <= 0)
        return;
    if (m_present)
        beginRemoveRows({}, 0, count - 1);
    m_entries.remove(0, count);
    if (m_present)
        endRemoveRows();
}

void LogModel::noteGap()
{
    m_gap = true;
    if (m_entries.size() == capacity) {
        removeOldest(1);
        ++m_evicted;
        if (m_present)
            emit evictedChanged();
    }
}

void LogModel::append(const QString &message, const QString &severity)
{
    if (!message.isEmpty()) {
        appendBatch({QVariantMap{
            {"timestamp", QDateTime::currentDateTimeUtc().toString(Qt::ISODateWithMs)},
            {"message", message.simplified().left(2000)},
            {"severity", severity}
        }});
    }
}

void LogModel::appendBatch(QList<QVariantMap> entries)
{
    if (entries.isEmpty())
        return;

    const qsizetype total = m_entries.size() + entries.size();
    // Reserve room for one combined loss notice whenever earlier entries are missing.
    const int limit = capacity - (m_gap || m_evicted || total > capacity ? 1 : 0);
    const int expired = qMax<qsizetype>(0, total - limit);
    const int retainedToRemove = qMin<qsizetype>(expired, m_entries.size());
    removeOldest(retainedToRemove);
    entries.remove(0, expired - retainedToRemove);
    if (expired) {
        m_evicted += expired;
        if (m_present)
            emit evictedChanged();
    }

    for (auto &entry : entries)
        entry.insert("key", ++m_sequence);
    if (m_present)
        beginInsertRows({}, m_entries.size(), m_entries.size() + entries.size() - 1);
    m_entries.append(std::move(entries));
    if (m_present)
        endInsertRows();
}

void LogModel::clear()
{
    removeOldest(m_entries.size());
    m_gap = false;
    m_evicted = 0;
    if (m_present)
        emit evictedChanged();
}
