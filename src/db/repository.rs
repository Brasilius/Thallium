//! Postgres repository for writing inventory snapshots and querying indexed items.

use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::db::models::{
    IndexedItemRow, InventoryItem, ItemComponent, ItemQueryFilter, MAX_QUERY_LIMIT,
    ModelValidationError, NewInventoryItem, NewSnapshot, Player, Snapshot,
};
use crate::error::{Result, ThalliumError};

/// Default maximum container nesting depth enforced before opening a write transaction.
pub const DEFAULT_MAX_CONTAINER_DEPTH: usize = 16;

/// Postgres repository for player inventory snapshots and secondary-index queries.
#[derive(Debug, Clone)]
pub struct SnapshotRepository {
    pool: PgPool,
}

impl SnapshotRepository {
    /// Creates a new repository backed by the given Postgres connection pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the underlying Postgres connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Validates and atomically inserts a player upsert, snapshot row, inventory items, and components.
    pub async fn insert_snapshot(
        &self,
        snapshot: &NewSnapshot,
        items: &[NewInventoryItem],
    ) -> Result<Snapshot> {
        snapshot.validate().map_err(validation_error)?;
        NewInventoryItem::validate_top_level_batch(items, DEFAULT_MAX_CONTAINER_DEPTH)
            .map_err(validation_error)?;

        let mut tx = self.pool.begin().await?;

        sqlx::query(
            "INSERT INTO players (uuid, last_seen_at) \
             VALUES ($1, COALESCE($2, NOW())) \
             ON CONFLICT (uuid) DO UPDATE \
             SET last_seen_at = GREATEST(players.last_seen_at, EXCLUDED.last_seen_at)",
        )
        .bind(snapshot.player_uuid)
        .bind(snapshot.captured_at)
        .execute(&mut *tx)
        .await?;

        let inserted_snapshot = sqlx::query_as::<_, Snapshot>(
            "INSERT INTO snapshots (player_uuid, bucket, object_key, etag, captured_at) \
             VALUES ($1, $2, $3, $4, COALESCE($5, NOW())) \
             RETURNING id, player_uuid, bucket, object_key, etag, captured_at",
        )
        .bind(snapshot.player_uuid)
        .bind(&snapshot.bucket)
        .bind(&snapshot.object_key)
        .bind(&snapshot.etag)
        .bind(snapshot.captured_at)
        .fetch_one(&mut *tx)
        .await?;

        let mut stack: Vec<(Option<i64>, &NewInventoryItem)> = Vec::with_capacity(items.len());
        for item in items.iter().rev() {
            stack.push((None, item));
        }

        while let Some((parent_item_id, item)) = stack.pop() {
            let item_id: i64 = sqlx::query_scalar(
                "INSERT INTO inventory_items \
                 (snapshot_id, parent_item_id, slot, slot_range, item_id, count) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 RETURNING id",
            )
            .bind(inserted_snapshot.id)
            .bind(parent_item_id)
            .bind(item.slot)
            .bind(item.slot_range)
            .bind(&item.item_id)
            .bind(item.count)
            .fetch_one(&mut *tx)
            .await?;

            if !item.components.is_empty() {
                let keys: Vec<&str> = item
                    .components
                    .iter()
                    .map(|c| c.component_key.as_str())
                    .collect();
                let values: Vec<&serde_json::Value> =
                    item.components.iter().map(|c| &c.component_value).collect();

                sqlx::query(
                    "INSERT INTO item_components (inventory_item_id, component_key, component_value) \
                     SELECT $1, k, v FROM UNNEST($2::text[], $3::jsonb[]) AS t(k, v)",
                )
                .bind(item_id)
                .bind(&keys)
                .bind(&values)
                .execute(&mut *tx)
                .await?;
            }

            for child in item.nested_items.iter().rev() {
                stack.push((Some(item_id), child));
            }
        }

        tx.commit().await?;
        Ok(inserted_snapshot)
    }

    /// Returns `true` if a snapshot with the given `(player_uuid, etag)` already exists.
    pub async fn has_snapshot_with_etag(&self, player_uuid: Uuid, etag: &str) -> Result<bool> {
        let exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM snapshots WHERE player_uuid = $1 AND etag = $2)",
        )
        .bind(player_uuid)
        .bind(etag)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Queries indexed inventory items joined with snapshot metadata using filter, sort, and pagination rules.
    pub async fn query_items(&self, filter: &ItemQueryFilter) -> Result<Vec<IndexedItemRow>> {
        filter.validate().map_err(validation_error)?;
        let mut qb = build_item_query(filter);
        let rows = qb
            .build_query_as::<IndexedItemRow>()
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Lists all tracked players ordered by most recently seen first.
    pub async fn list_players(&self) -> Result<Vec<Player>> {
        let players = sqlx::query_as::<_, Player>(
            "SELECT uuid, last_seen_at FROM players ORDER BY last_seen_at DESC, uuid ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(players)
    }

    /// Lists snapshots for a player ordered newest-first with clamped pagination bounds.
    pub async fn list_snapshots_for_player(
        &self,
        player_uuid: Uuid,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Snapshot>> {
        let clamped_limit = limit.clamp(1, MAX_QUERY_LIMIT);
        let clamped_offset = offset.max(0);
        let snapshots = sqlx::query_as::<_, Snapshot>(
            "SELECT id, player_uuid, bucket, object_key, etag, captured_at \
             FROM snapshots \
             WHERE player_uuid = $1 \
             ORDER BY captured_at DESC, id DESC \
             LIMIT $2 OFFSET $3",
        )
        .bind(player_uuid)
        .bind(clamped_limit)
        .bind(clamped_offset)
        .fetch_all(&self.pool)
        .await?;
        Ok(snapshots)
    }

    /// Fetches a single snapshot by primary key.
    pub async fn get_snapshot(&self, snapshot_id: i64) -> Result<Option<Snapshot>> {
        let snapshot = sqlx::query_as::<_, Snapshot>(
            "SELECT id, player_uuid, bucket, object_key, etag, captured_at \
             FROM snapshots \
             WHERE id = $1",
        )
        .bind(snapshot_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(snapshot)
    }

    /// Fetches all inventory items belonging to a snapshot in deterministic container/slot order.
    pub async fn get_snapshot_items(&self, snapshot_id: i64) -> Result<Vec<InventoryItem>> {
        let items = sqlx::query_as::<_, InventoryItem>(
            "SELECT id, snapshot_id, parent_item_id, slot, slot_range, item_id, count \
             FROM inventory_items \
             WHERE snapshot_id = $1 \
             ORDER BY parent_item_id ASC NULLS FIRST, slot_range ASC, slot ASC NULLS LAST, id ASC",
        )
        .bind(snapshot_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(items)
    }

    /// Fetches all data components attached to an inventory item ordered by key.
    pub async fn get_item_components(&self, inventory_item_id: i64) -> Result<Vec<ItemComponent>> {
        let components = sqlx::query_as::<_, ItemComponent>(
            "SELECT id, inventory_item_id, component_key, component_value \
             FROM item_components \
             WHERE inventory_item_id = $1 \
             ORDER BY component_key ASC",
        )
        .bind(inventory_item_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(components)
    }
}

pub(crate) fn build_item_query(filter: &ItemQueryFilter) -> QueryBuilder<Postgres> {
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT ii.id, ii.snapshot_id, s.player_uuid, ii.parent_item_id, \
         ii.slot, ii.slot_range, ii.item_id, ii.count, \
         s.bucket, s.object_key, s.captured_at \
         FROM inventory_items ii \
         INNER JOIN snapshots s ON s.id = ii.snapshot_id",
    );

    let mut has_where = false;

    if let Some(player_uuid) = filter.player_uuid {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("s.player_uuid = ").push_bind(player_uuid);
    }

    if let Some(snapshot_id) = filter.snapshot_id {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("ii.snapshot_id = ").push_bind(snapshot_id);
    }

    if let Some(slot_range) = filter.slot_range {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("ii.slot_range = ").push_bind(slot_range);
    }

    if let Some(pattern) = filter.escaped_item_id_like_pattern() {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("ii.item_id ILIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\'");
    }

    if let Some(min_count) = filter.min_count {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("ii.count >= ").push_bind(min_count);
    }

    if let Some(component_key) = filter
        .component_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push(
            "EXISTS (SELECT 1 FROM item_components ic \
             WHERE ic.inventory_item_id = ii.id AND ic.component_key = ",
        )
        .push_bind(component_key.to_owned())
        .push(")");
    }

    if filter.top_level_only {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("ii.parent_item_id IS NULL");
    }

    if let Some(captured_after) = filter.captured_after {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("s.captured_at >= ").push_bind(captured_after);
    }

    if let Some(captured_before) = filter.captured_before {
        push_where_conjunction(&mut qb, &mut has_where);
        qb.push("s.captured_at <= ").push_bind(captured_before);
    }

    qb.push(" ORDER BY ")
        .push(filter.sort_by.as_sql_column())
        .push(" ")
        .push(filter.sort_order.as_sql())
        .push(", ii.id ASC LIMIT ")
        .push_bind(filter.effective_limit())
        .push(" OFFSET ")
        .push_bind(filter.effective_offset());

    qb
}

fn push_where_conjunction(qb: &mut QueryBuilder<Postgres>, has_where: &mut bool) {
    if *has_where {
        qb.push(" AND ");
    } else {
        qb.push(" WHERE ");
        *has_where = true;
    }
}

fn validation_error(err: ModelValidationError) -> ThalliumError {
    ThalliumError::Database(sqlx::Error::Decode(Box::new(err)))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::db::models::{SlotRange, SortBy, SortOrder};

    #[test]
    fn build_item_query_default_has_no_where_and_uses_default_order_and_bounds() {
        let filter = ItemQueryFilter::default();
        let qb = build_item_query(&filter);
        let sql_str = qb.sql();
        let sql = sql_str.as_str();

        assert!(!sql.contains(" WHERE "));
        assert!(sql.ends_with(" ORDER BY s.captured_at DESC, ii.id ASC LIMIT $1 OFFSET $2"));
    }

    #[test]
    fn build_item_query_includes_all_active_predicates_in_order() {
        let now = Utc::now();
        let filter = ItemQueryFilter {
            player_uuid: Some(Uuid::nil()),
            snapshot_id: Some(42),
            slot_range: Some(SlotRange::Hotbar),
            item_id_query: Some("  diamond_pickaxe  ".to_owned()),
            min_count: Some(4),
            component_key: Some("  minecraft:enchantments ".to_owned()),
            top_level_only: true,
            captured_after: Some(now),
            captured_before: Some(now),
            sort_by: SortBy::Count,
            sort_order: SortOrder::Asc,
            limit: Some(5000),
            offset: Some(-5),
        };

        let qb = build_item_query(&filter);
        let sql_str = qb.sql();
        let sql = sql_str.as_str();

        assert!(sql.contains(" WHERE s.player_uuid = $1"));
        assert!(sql.contains(" AND ii.snapshot_id = $2"));
        assert!(sql.contains(" AND ii.slot_range = $3"));
        assert!(sql.contains(" AND ii.item_id ILIKE $4 ESCAPE '\\'"));
        assert!(sql.contains(" AND ii.count >= $5"));
        assert!(sql.contains(
            " AND EXISTS (SELECT 1 FROM item_components ic WHERE ic.inventory_item_id = ii.id AND ic.component_key = $6)"
        ));
        assert!(sql.contains(" AND ii.parent_item_id IS NULL"));
        assert!(sql.contains(" AND s.captured_at >= $7"));
        assert!(sql.contains(" AND s.captured_at <= $8"));
        assert!(sql.ends_with(" ORDER BY ii.count ASC, ii.id ASC LIMIT $9 OFFSET $10"));
    }

    #[test]
    fn build_item_query_ignores_blank_text_filters() {
        let filter = ItemQueryFilter {
            item_id_query: Some("   ".to_owned()),
            component_key: Some(" \t ".to_owned()),
            ..Default::default()
        };

        let qb = build_item_query(&filter);
        let sql_str = qb.sql();
        let sql = sql_str.as_str();

        assert!(!sql.contains(" WHERE "));
        assert!(!sql.contains("ILIKE"));
        assert!(!sql.contains("item_components"));
    }

    #[test]
    fn build_item_query_supports_every_sort_column_and_order() {
        for sort_by in SortBy::ALL {
            for sort_order in [SortOrder::Asc, SortOrder::Desc] {
                let filter = ItemQueryFilter {
                    sort_by,
                    sort_order,
                    ..Default::default()
                };
                let qb = build_item_query(&filter);
                let expected = format!(
                    " ORDER BY {} {}, ii.id ASC LIMIT $1 OFFSET $2",
                    sort_by.as_sql_column(),
                    sort_order.as_sql()
                );
                assert!(qb.sql().as_str().ends_with(&expected));
            }
        }
    }

    #[test]
    fn validation_error_maps_to_database_decode_error() {
        let err = validation_error(ModelValidationError::InvertedTimeRange);
        match err {
            ThalliumError::Database(sqlx::Error::Decode(inner)) => {
                assert!(inner.to_string().contains("captured_after"));
            }
            other => panic!("expected Database(Decode(_)), got {other:?}"),
        }
    }
}
