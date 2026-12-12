#pragma once

#include <QAbstractListModel>
#include <QSet>
#include <QTimer>
#include <array>

class Backend;

class ProfileTable final : public QAbstractListModel
{
    Q_OBJECT
    Q_PROPERTY(bool grouped READ grouped WRITE setGrouped NOTIFY groupedChanged)
    Q_PROPERTY(int sortColumn READ sortColumn NOTIFY sortChanged)
    Q_PROPERTY(int sortDirection READ sortDirection NOTIFY sortChanged)
    Q_PROPERTY(QVariantMap activeFilters READ activeFilters NOTIFY filtersChanged)

public:
    explicit ProfileTable(Backend &backend, QObject *parent = nullptr);

    bool grouped() const { return m_grouped; }
    void setGrouped(bool grouped);
    int sortColumn() const { return m_sortColumn; }
    int sortDirection() const { return m_sortDirection; }
    QVariantMap activeFilters() const;

    int rowCount(const QModelIndex &parent = {}) const override;
    QVariant data(const QModelIndex &index, int role) const override;
    QHash<int, QByteArray> roleNames() const override;

    Q_INVOKABLE void cycleSort(int column);
    Q_INVOKABLE void setSort(int column, int direction);
    Q_INVOKABLE void filter(int column, const QString &text);
    Q_INVOKABLE void setFilters(const QVariantMap &rules);
    Q_INVOKABLE void clearFilters();
    Q_INVOKABLE QString keyAt(int row) const;
    Q_INVOKABLE int indexOf(const QString &key) const;
    Q_INVOKABLE QString groupAt(int row) const;
    Q_INVOKABLE QString profileAt(int row) const;
    Q_INVOKABLE int groupIndex(const QString &group) const;
    Q_INVOKABLE QVariantList matching(const QString &group = {}) const;
    Q_INVOKABLE QVariantList range(const QString &first, const QString &last) const;
    Q_INVOKABLE QVariantMap profile(const QString &id) const;
    Q_INVOKABLE int nextProfile(int from, int direction) const;

signals:
    void layoutRestored();
    void groupedChanged();
    void sortChanged();
    void filtersChanged();
    void orderAboutToChange();
    void orderChanged();

private:
    enum Column { Number, Type, Core, Name, Headers, Rate, Rank, Rx, Tx, ColumnCount };
    struct FilterTerm {
        QString text;
        bool negated;
    };
    struct Filter {
        QString rule;
        QList<FilterTerm> terms;
    };
    struct Row {
        bool header = false;
        QString id;
        QString group;
        QString title;
        QString reason;
        QString estimate;
        QString measurementTip;
        bool missing = false;
        std::array<QVariant, ColumnCount> values;
        QVariantList cells;

        QString key() const { return header ? QStringLiteral("group:") + id : id; }
        bool operator==(const Row &other) const;
    };
    void rebuild();
    void scheduleRefresh();
    Row makeRow(const QVariantMap &item, int number) const;
    static Row makeGroupHeader(const QVariantMap &group);
    static Filter parseFilter(QString rule);
    bool matches(const Row &row) const;
    bool orderedBefore(const Row &left, const Row &right) const;
    void updateMeasurements();
    void reorderMeasurements(const QSet<QString> &sortKeysChanged);
    void moveMeasurement(const QString &id);
    bool rowOrderedBefore(const Row &left, const Row &right) const;
    void resetRankFetch();
    void requestRanks();
    void receiveRanks(const QVariantMap &event);
    void replaceRanks(QHash<QString, QVariantMap> ranks);
    void restoreRanks(const QVariantMap &state);
    void indexRows();
    void processEvent(const QString &name, const QVariantMap &event);
    void clearScan();

    QTimer m_refreshTimer;
    QTimer m_rankDeadline;
    QVariantList m_liveValues;
    qint64 m_scan = 0;
    qint64 m_latestScan = 0;
    QVariant m_generation;
    bool m_scanPublishing = false;
    QHash<QString, QVariantMap> m_provisional;
    QHash<QString, QVariantMap> m_committedRanks;
    QHash<QString, QVariantMap> m_ranks;
    qint64 m_rankRevision = 0;
    int m_rankRequest = 0;
    QVariantList m_rankParts;
    QVariantMap m_outcomes;
    QSet<QString> m_dirtyRows;
    bool m_fullRefresh = true;
    bool m_waitingForForegroundSnapshot = false;
    bool m_restoreLayout = true;

    Backend &m_backend;
    QList<Row> m_rows;
    QHash<QString, int> m_indices;
    QHash<QString, int> m_groupOrder;
    struct Profile {
        QVariantMap data;
        int number;
    };
    QHash<QString, Profile> m_profiles;
    QVariantList m_snapshotProfiles;
    QVariantList m_snapshotGroups;
    std::array<Filter, ColumnCount> m_filters;
    bool m_grouped = false;
    int m_sortColumn = -1;
    int m_sortDirection = 0;
};
