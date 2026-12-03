#pragma once

#include <QAbstractListModel>
#include <QSortFilterProxyModel>
#include <QVariantMap>

class LogFilterModel final : public QSortFilterProxyModel
{
    Q_OBJECT

public:
    LogFilterModel();
    Q_INVOKABLE void selectSeverity(const QString &severity);
    Q_INVOKABLE qint64 keyAt(int row) const;
    Q_INVOKABLE int indexOf(qint64 key) const;
    Q_INVOKABLE QVariantList entriesBetween(qint64 first, qint64 last) const;

};

class LogModel final : public QAbstractListModel
{
    Q_OBJECT
    Q_PROPERTY(qint64 evicted READ evicted NOTIFY evictedChanged)
    Q_PROPERTY(bool hasEntries READ hasEntries NOTIFY hasEntriesChanged)
    Q_PROPERTY(LogFilterModel *filtered READ filtered CONSTANT)

public:
    enum Role { EntryRole = Qt::UserRole, SeverityRole };
    LogModel();
    LogFilterModel *filtered() { return &m_filtered; }
    int rowCount(const QModelIndex &parent = {}) const override;
    QVariant data(const QModelIndex &index, int role) const override;
    QHash<int, QByteArray> roleNames() const override;

    bool hasEntries() const { return rowCount() > 0; }
    qint64 evicted() const { return m_present ? m_evicted : 0; }
    Q_INVOKABLE qint64 keyAt(int row) const;
    Q_INVOKABLE int indexOf(qint64 key) const;
    void append(const QString &message, const QString &severity = "info", const QString &debugInfo = {});
    void appendBatch(QList<QVariantMap> entries);
    void setPresent(bool present);
    void noteGap();
    void clear();

signals:
    void evictedChanged();
    void hasEntriesChanged();

private:
    void removeOldest(int count);

    QList<QVariantMap> m_entries;
    qint64 m_sequence = 0;
    qint64 m_evicted = 0;
    bool m_present = false;
    bool m_gap = false;
    LogFilterModel m_filtered;
};
