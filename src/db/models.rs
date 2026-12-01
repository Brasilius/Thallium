//! Postgres row models, domain enums, and query filter/sort types for the secondary index.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

/// Default page size applied when [`ItemQueryFilter::limit`] is `None`.
pub const DEFAULT_QUERY_LIMIT: i64 = 100;

/// Maximum page size allowed by [`ItemQueryFilter::effective_limit`].
pub const MAX_QUERY_LIMIT: i64 = 1_000;

/// Row in the `players` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct Player {
    /// Minecraft player UUID.
    pub uuid: Uuid,
    /// Timestamp of the most recent snapshot observed for this player.
    pub last_seen_at: DateTime<Utc>,
}

/// Row in the `snapshots` table linking a player snapshot to object storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct Snapshot {
    /// Auto-generated surrogate primary key.
    pub id: i64,
    /// Player UUID owning this snapshot.
    pub player_uuid: Uuid,
    /// Object storage bucket name.
    pub bucket: String,
    /// Object storage key within `bucket`.
    pub object_key: String,
    /// Optional SHA-256 ETag of the stored object payload.
    pub etag: Option<String>,
    /// Timestamp when the snapshot was captured.
    pub captured_at: DateTime<Utc>,
}

/// Inventory slot region matching the `inventory_items.slot_range` check constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum SlotRange {
    /// Player hotbar (`slot` in `0..=8`, top-level).
    Hotbar,
    /// Player main inventory (`slot` in `9..=35`, top-level).
    Main,
    /// Player armor slots (`slot` in `100..=103`, top-level).
    Armor,
    /// Player offhand slot (`slot == -106`, top-level).
    Offhand,
    /// Player ender chest (`slot` in `0..=26`, top-level).
    EnderChest,
    /// Item nested inside a shulker box (`slot` in `0..=26`, requires `parent_item_id`).
    ShulkerBox,
    /// Item nested inside a bundle (`slot` is `None`, requires `parent_item_id`).
    Bundle,
}

impl SlotRange {
    /// All slot range variants in canonical display order.
    pub const ALL: [Self; 7] = [
        Self::Hotbar,
        Self::Main,
        Self::Armor,
        Self::Offhand,
        Self::EnderChest,
        Self::ShulkerBox,
        Self::Bundle,
    ];

    /// Returns the canonical snake_case database representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hotbar => "hotbar",
            Self::Main => "main",
            Self::Armor => "armor",
            Self::Offhand => "offhand",
            Self::EnderChest => "ender_chest",
            Self::ShulkerBox => "shulker_box",
            Self::Bundle => "bundle",
        }
    }

    /// Returns a human-readable label for UI display.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hotbar => "Hotbar",
            Self::Main => "Main",
            Self::Armor => "Armor",
            Self::Offhand => "Offhand",
            Self::EnderChest => "Ender Chest",
            Self::ShulkerBox => "Shulker Box",
            Self::Bundle => "Bundle",
        }
    }

    /// Returns `true` if this range represents a top-level player or ender-chest slot.
    pub const fn is_top_level(self) -> bool {
        matches!(
            self,
            Self::Hotbar | Self::Main | Self::Armor | Self::Offhand | Self::EnderChest
        )
    }

    /// Returns `true` if this range represents an item nested inside another container item.
    pub const fn is_nested(self) -> bool {
        matches!(self, Self::ShulkerBox | Self::Bundle)
    }

    /// Checks whether `slot` satisfies the Postgres `chk_inventory_items_slot_invariants` rule.
    pub const fn is_valid_slot(self, slot: Option<i16>) -> bool {
        matches!(
            (self, slot),
            (Self::Hotbar, Some(0..=8))
                | (Self::Main, Some(9..=35))
                | (Self::Armor, Some(100..=103))
                | (Self::Offhand, Some(-106))
                | (Self::EnderChest, Some(0..=26))
                | (Self::ShulkerBox, Some(0..=26))
                | (Self::Bundle, None)
        )
    }

    /// Maps a raw Minecraft `Inventory` NBT slot index to its top-level [`SlotRange`].
    ///
    /// Returns `None` for unrecognized slot indices. Ender chest slots (`0..=26`) overlap with
    /// player inventory slots and must be tagged as [`SlotRange::EnderChest`] from `EnderItems`.
    pub const fn from_player_inventory_slot(slot: i16) -> Option<Self> {
        match slot {
            0..=8 => Some(Self::Hotbar),
            9..=35 => Some(Self::Main),
            100..=103 => Some(Self::Armor),
            -106 => Some(Self::Offhand),
            _ => None,
        }
    }
}

impl fmt::Display for SlotRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unrecognized [`SlotRange`] string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSlotRangeError {
    invalid: String,
}

impl fmt::Display for ParseSlotRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown slot_range '{}'", self.invalid)
    }
}

impl std::error::Error for ParseSlotRangeError {}

impl FromStr for SlotRange {
    type Err = ParseSlotRangeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "hotbar" => Ok(Self::Hotbar),
            "main" => Ok(Self::Main),
            "armor" => Ok(Self::Armor),
            "offhand" => Ok(Self::Offhand),
            "ender_chest" => Ok(Self::EnderChest),
            "shulker_box" => Ok(Self::ShulkerBox),
            "bundle" => Ok(Self::Bundle),
            _ => Err(ParseSlotRangeError {
                invalid: s.to_owned(),
            }),
        }
    }
}

/// Validation failure for database write payloads and query filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelValidationError {
    /// A required text field was empty or whitespace-only.
    EmptyField { field: &'static str },
    /// An item count was zero or negative.
    InvalidCount { count: i32 },
    /// A slot index violated the `SlotRange` bounds.
    InvalidSlot {
        slot_range: SlotRange,
        slot: Option<i16>,
    },
    /// A top-level item used a nested-only `SlotRange`.
    ExpectedTopLevelSlotRange { slot_range: SlotRange },
    /// A nested item used a top-level-only `SlotRange`.
    ExpectedNestedSlotRange { slot_range: SlotRange },
    /// Two items inside the same container claimed the same slot index.
    DuplicateSlot { slot_range: SlotRange, slot: i16 },
    /// Two components on the same item shared the same `component_key`.
    DuplicateComponentKey { component_key: String },
    /// Nested container depth exceeded the configured limit.
    MaxDepthExceeded { depth: usize, max_depth: usize },
    /// `captured_after` was later than `captured_before`.
    InvertedTimeRange,
    /// `min_count` in a query filter was zero or negative.
    InvalidMinCount { min_count: i32 },
}

impl fmt::Display for ModelValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField { field } => write!(f, "field '{field}' must not be blank"),
            Self::InvalidCount { count } => {
                write!(f, "item count must be positive, got {count}")
            }
            Self::InvalidSlot { slot_range, slot } => {
                write!(f, "slot {slot:?} is invalid for slot_range '{slot_range}'")
            }
            Self::ExpectedTopLevelSlotRange { slot_range } => {
                write!(
                    f,
                    "top-level item cannot use nested slot_range '{slot_range}'"
                )
            }
            Self::ExpectedNestedSlotRange { slot_range } => {
                write!(
                    f,
                    "nested item cannot use top-level slot_range '{slot_range}'"
                )
            }
            Self::DuplicateSlot { slot_range, slot } => {
                write!(f, "duplicate slot {slot} in slot_range '{slot_range}'")
            }
            Self::DuplicateComponentKey { component_key } => {
                write!(f, "duplicate component_key '{component_key}'")
            }
            Self::MaxDepthExceeded { depth, max_depth } => {
                write!(
                    f,
                    "container nesting depth {depth} exceeds max_depth {max_depth}"
                )
            }
            Self::InvertedTimeRange => {
                f.write_str("captured_after must be less than or equal to captured_before")
            }
            Self::InvalidMinCount { min_count } => {
                write!(f, "min_count must be positive, got {min_count}")
            }
        }
    }
}

impl std::error::Error for ModelValidationError {}

/// Row in the `inventory_items` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct InventoryItem {
    /// Auto-generated surrogate primary key.
    pub id: i64,
    /// Snapshot containing this item.
    pub snapshot_id: i64,
    /// Parent container item ID when nested inside a shulker box or bundle.
    pub parent_item_id: Option<i64>,
    /// Slot index within the container (`None` for unslotted containers such as bundles).
    pub slot: Option<i16>,
    /// Logical slot region.
    pub slot_range: SlotRange,
    /// Namespaced Minecraft item identifier (e.g., `minecraft:diamond_pickaxe`).
    pub item_id: String,
    /// Stack size (`> 0`).
    pub count: i32,
}

/// Row in the `item_components` table storing data components or legacy NBT tag entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct ItemComponent {
    /// Auto-generated surrogate primary key.
    pub id: i64,
    /// Inventory item to which this component belongs.
    pub inventory_item_id: i64,
    /// Component identifier (e.g., `minecraft:enchantments` or `tag.Enchantments`).
    pub component_key: String,
    /// JSONB payload for the component value.
    pub component_value: serde_json::Value,
}

/// Joined view of an [`InventoryItem`] with its owning [`Snapshot`] metadata for TUI search/browse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct IndexedItemRow {
    /// `inventory_items.id`
    pub id: i64,
    /// `inventory_items.snapshot_id`
    pub snapshot_id: i64,
    /// `snapshots.player_uuid`
    pub player_uuid: Uuid,
    /// `inventory_items.parent_item_id`
    pub parent_item_id: Option<i64>,
    /// `inventory_items.slot`
    pub slot: Option<i16>,
    /// `inventory_items.slot_range`
    pub slot_range: SlotRange,
    /// `inventory_items.item_id`
    pub item_id: String,
    /// `inventory_items.count`
    pub count: i32,
    /// `snapshots.bucket`
    pub bucket: String,
    /// `snapshots.object_key`
    pub object_key: String,
    /// `snapshots.captured_at`
    pub captured_at: DateTime<Utc>,
}

/// Input payload for inserting a new snapshot row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSnapshot {
    /// Player UUID owning the snapshot.
    pub player_uuid: Uuid,
    /// Destination object storage bucket.
    pub bucket: String,
    /// Object key within `bucket`.
    pub object_key: String,
    /// Optional SHA-256 ETag of the stored object.
    pub etag: Option<String>,
    /// Capture timestamp; defaults to `NOW()` in Postgres when `None`.
    pub captured_at: Option<DateTime<Utc>>,
}

impl NewSnapshot {
    /// Validates text constraints matching the `snapshots` table DDL.
    pub fn validate(&self) -> Result<(), ModelValidationError> {
        if self.bucket.trim().is_empty() {
            return Err(ModelValidationError::EmptyField { field: "bucket" });
        }
        if self.object_key.trim().is_empty() {
            return Err(ModelValidationError::EmptyField {
                field: "object_key",
            });
        }
        if let Some(etag) = &self.etag
            && etag.trim().is_empty()
        {
            return Err(ModelValidationError::EmptyField { field: "etag" });
        }
        Ok(())
    }
}

/// Input payload for inserting an item component attached to a new inventory item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewItemComponent {
    /// Component identifier.
    pub component_key: String,
    /// JSON value stored in `item_components.component_value`.
    pub component_value: serde_json::Value,
}

/// Input payload for inserting a new inventory item and its recursive nested contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewInventoryItem {
    /// Slot index (`None` for bundles).
    pub slot: Option<i16>,
    /// Logical slot region.
    pub slot_range: SlotRange,
    /// Namespaced Minecraft item identifier.
    pub item_id: String,
    /// Stack size (`> 0`).
    pub count: i32,
    /// Data components or translated legacy tag metadata for this item.
    pub components: Vec<NewItemComponent>,
    /// Recursive nested items (e.g., contents of a shulker box or bundle).
    pub nested_items: Vec<NewInventoryItem>,
}

impl NewInventoryItem {
    /// Validates this top-level item and its recursive container subtree up to `max_depth`.
    pub fn validate_top_level(&self, max_depth: usize) -> Result<(), ModelValidationError> {
        if !self.slot_range.is_top_level() {
            return Err(ModelValidationError::ExpectedTopLevelSlotRange {
                slot_range: self.slot_range,
            });
        }
        self.validate_node(0, max_depth)
    }

    /// Validates a slice of top-level items, checking both node invariants and unique top-level slots.
    pub fn validate_top_level_batch(
        items: &[Self],
        max_depth: usize,
    ) -> Result<(), ModelValidationError> {
        let mut seen_slots = HashSet::new();
        for item in items {
            item.validate_top_level(max_depth)?;
            if let Some(slot) = item.slot
                && !seen_slots.insert((item.slot_range, slot))
            {
                return Err(ModelValidationError::DuplicateSlot {
                    slot_range: item.slot_range,
                    slot,
                });
            }
        }
        Ok(())
    }

    fn validate_node(&self, depth: usize, max_depth: usize) -> Result<(), ModelValidationError> {
        if depth > max_depth {
            return Err(ModelValidationError::MaxDepthExceeded { depth, max_depth });
        }
        if self.item_id.trim().is_empty() {
            return Err(ModelValidationError::EmptyField { field: "item_id" });
        }
        if self.count <= 0 {
            return Err(ModelValidationError::InvalidCount { count: self.count });
        }
        if !self.slot_range.is_valid_slot(self.slot) {
            return Err(ModelValidationError::InvalidSlot {
                slot_range: self.slot_range,
                slot: self.slot,
            });
        }

        let mut seen_keys = HashSet::with_capacity(self.components.len());
        for component in &self.components {
            if component.component_key.trim().is_empty() {
                return Err(ModelValidationError::EmptyField {
                    field: "component_key",
                });
            }
            if !seen_keys.insert(component.component_key.as_str()) {
                return Err(ModelValidationError::DuplicateComponentKey {
                    component_key: component.component_key.clone(),
                });
            }
        }

        let mut seen_nested_slots = HashSet::new();
        for child in &self.nested_items {
            if !child.slot_range.is_nested() {
                return Err(ModelValidationError::ExpectedNestedSlotRange {
                    slot_range: child.slot_range,
                });
            }
            child.validate_node(depth + 1, max_depth)?;
            if let Some(slot) = child.slot
                && !seen_nested_slots.insert(slot)
            {
                return Err(ModelValidationError::DuplicateSlot {
                    slot_range: child.slot_range,
                    slot,
                });
            }
        }

        Ok(())
    }
}

/// Sort column for item search queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    /// Sort by `inventory_items.item_id`.
    ItemId,
    /// Sort by `inventory_items.count`.
    Count,
    /// Sort by `snapshots.captured_at`.
    #[default]
    CapturedAt,
    /// Sort by `inventory_items.slot_range`.
    SlotRange,
    /// Sort by `inventory_items.slot`.
    Slot,
    /// Sort by `snapshots.player_uuid`.
    PlayerUuid,
}

impl SortBy {
    /// All sort columns in canonical table header order.
    pub const ALL: [Self; 6] = [
        Self::ItemId,
        Self::Count,
        Self::SlotRange,
        Self::Slot,
        Self::PlayerUuid,
        Self::CapturedAt,
    ];

    /// Returns the static SQL column expression corresponding to this sort key.
    pub const fn as_sql_column(self) -> &'static str {
        match self {
            Self::ItemId => "ii.item_id",
            Self::Count => "ii.count",
            Self::CapturedAt => "s.captured_at",
            Self::SlotRange => "ii.slot_range",
            Self::Slot => "ii.slot",
            Self::PlayerUuid => "s.player_uuid",
        }
    }

    /// Returns a human-readable column header label for UI display.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ItemId => "Item",
            Self::Count => "Count",
            Self::CapturedAt => "Captured",
            Self::SlotRange => "Range",
            Self::Slot => "Slot",
            Self::PlayerUuid => "Player",
        }
    }

    /// Returns the natural initial sort direction when selecting this column.
    pub const fn default_order(self) -> SortOrder {
        match self {
            Self::Count | Self::CapturedAt => SortOrder::Desc,
            Self::ItemId | Self::SlotRange | Self::Slot | Self::PlayerUuid => SortOrder::Asc,
        }
    }
}

/// Sort direction for item search queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// Ascending (`ASC`).
    Asc,
    /// Descending (`DESC`).
    #[default]
    Desc,
}

impl SortOrder {
    /// Returns the static SQL direction keyword.
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }

    /// Returns the opposite sort direction (useful for toggling column headers in the TUI).
    pub const fn toggle(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

/// Filter, sort, and pagination parameters for querying indexed inventory items.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ItemQueryFilter {
    /// Restrict results to a specific player UUID.
    pub player_uuid: Option<Uuid>,
    /// Restrict results to a specific snapshot ID.
    pub snapshot_id: Option<i64>,
    /// Restrict results to a specific slot range.
    pub slot_range: Option<SlotRange>,
    /// Case-insensitive substring match against `item_id`.
    pub item_id_query: Option<String>,
    /// Minimum stack count (`count >= min_count`).
    pub min_count: Option<i32>,
    /// Restrict to items possessing a specific component key.
    pub component_key: Option<String>,
    /// Exclude nested container items (`parent_item_id IS NULL`) when `true`.
    pub top_level_only: bool,
    /// Restrict to snapshots captured at or after this timestamp.
    pub captured_after: Option<DateTime<Utc>>,
    /// Restrict to snapshots captured at or before this timestamp.
    pub captured_before: Option<DateTime<Utc>>,
    /// Column to sort by.
    pub sort_by: SortBy,
    /// Sort direction.
    pub sort_order: SortOrder,
    /// Maximum number of rows to return (clamped to `1..=MAX_QUERY_LIMIT`).
    pub limit: Option<i64>,
    /// Row offset for pagination (clamped to `>= 0`).
    pub offset: Option<i64>,
}

impl ItemQueryFilter {
    /// Validates filter invariants before executing a query.
    pub fn validate(&self) -> Result<(), ModelValidationError> {
        if let (Some(after), Some(before)) = (self.captured_after, self.captured_before)
            && after > before
        {
            return Err(ModelValidationError::InvertedTimeRange);
        }
        if let Some(min_count) = self.min_count
            && min_count <= 0
        {
            return Err(ModelValidationError::InvalidMinCount { min_count });
        }
        Ok(())
    }

    /// Returns the clamped page size (`1..=MAX_QUERY_LIMIT`), defaulting to [`DEFAULT_QUERY_LIMIT`].
    pub fn effective_limit(&self) -> i64 {
        self.limit
            .unwrap_or(DEFAULT_QUERY_LIMIT)
            .clamp(1, MAX_QUERY_LIMIT)
    }

    /// Returns the non-negative row offset (`>= 0`).
    pub fn effective_offset(&self) -> i64 {
        self.offset.unwrap_or(0).max(0)
    }

    /// Returns the trimmed `item_id_query` if non-empty.
    pub fn normalized_item_id_query(&self) -> Option<&str> {
        self.item_id_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Formats [`Self::normalized_item_id_query`] as an escaped `%...%` pattern for `ILIKE ... ESCAPE '\'`.
    pub fn escaped_item_id_like_pattern(&self) -> Option<String> {
        let needle = self.normalized_item_id_query()?;
        let mut pattern = String::with_capacity(needle.len() + 2);
        pattern.push('%');
        for ch in needle.chars() {
            if matches!(ch, '\\' | '%' | '_') {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push('%');
        Some(pattern)
    }

    /// Updates sorting for a clicked column: toggles direction if active, otherwise resets to the column's default.
    pub fn toggle_sort(&mut self, column: SortBy) {
        if self.sort_by == column {
            self.sort_order = self.sort_order.toggle();
        } else {
            self.sort_by = column;
            self.sort_order = column.default_order();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(slot: Option<i16>, slot_range: SlotRange) -> NewInventoryItem {
        NewInventoryItem {
            slot,
            slot_range,
            item_id: "minecraft:stone".to_owned(),
            count: 1,
            components: vec![],
            nested_items: vec![],
        }
    }

    #[test]
    fn slot_range_parses_case_insensitively_and_validates_slots() {
        assert_eq!(
            SlotRange::from_str("  Ender_Chest "),
            Ok(SlotRange::EnderChest)
        );
        assert!(SlotRange::from_str("unknown").is_err());

        assert!(SlotRange::Hotbar.is_valid_slot(Some(0)));
        assert!(SlotRange::Hotbar.is_valid_slot(Some(8)));
        assert!(!SlotRange::Hotbar.is_valid_slot(Some(9)));
        assert!(SlotRange::Main.is_valid_slot(Some(9)));
        assert!(SlotRange::Main.is_valid_slot(Some(35)));
        assert!(!SlotRange::Main.is_valid_slot(Some(36)));
        assert!(SlotRange::Armor.is_valid_slot(Some(100)));
        assert!(SlotRange::Armor.is_valid_slot(Some(103)));
        assert!(!SlotRange::Armor.is_valid_slot(Some(99)));
        assert!(SlotRange::Offhand.is_valid_slot(Some(-106)));
        assert!(!SlotRange::Offhand.is_valid_slot(Some(0)));
        assert!(SlotRange::EnderChest.is_valid_slot(Some(26)));
        assert!(!SlotRange::EnderChest.is_valid_slot(Some(27)));
        assert!(SlotRange::ShulkerBox.is_valid_slot(Some(0)));
        assert!(!SlotRange::ShulkerBox.is_valid_slot(None));
        assert!(SlotRange::Bundle.is_valid_slot(None));
        assert!(!SlotRange::Bundle.is_valid_slot(Some(0)));

        assert_eq!(
            SlotRange::from_player_inventory_slot(0),
            Some(SlotRange::Hotbar)
        );
        assert_eq!(
            SlotRange::from_player_inventory_slot(9),
            Some(SlotRange::Main)
        );
        assert_eq!(
            SlotRange::from_player_inventory_slot(103),
            Some(SlotRange::Armor)
        );
        assert_eq!(
            SlotRange::from_player_inventory_slot(-106),
            Some(SlotRange::Offhand)
        );
        assert_eq!(SlotRange::from_player_inventory_slot(50), None);
    }

    #[test]
    fn snapshot_and_item_validation_reject_schema_violations() {
        let mut snap = NewSnapshot {
            player_uuid: Uuid::nil(),
            bucket: "snapshots".to_owned(),
            object_key: "players/nil/1.json".to_owned(),
            etag: Some("abc".to_owned()),
            captured_at: None,
        };
        assert_eq!(snap.validate(), Ok(()));

        snap.etag = Some("   ".to_owned());
        assert_eq!(
            snap.validate(),
            Err(ModelValidationError::EmptyField { field: "etag" })
        );

        let mut shulker = sample_item(Some(10), SlotRange::Main);
        shulker.item_id = "minecraft:shulker_box".to_owned();
        shulker.nested_items = vec![
            sample_item(Some(0), SlotRange::ShulkerBox),
            sample_item(None, SlotRange::Bundle),
        ];
        assert_eq!(shulker.validate_top_level(4), Ok(()));

        // Nested item using a top-level slot range must fail.
        let bad_nested = NewInventoryItem {
            nested_items: vec![sample_item(Some(0), SlotRange::Hotbar)],
            ..sample_item(Some(0), SlotRange::Hotbar)
        };
        assert_eq!(
            bad_nested.validate_top_level(4),
            Err(ModelValidationError::ExpectedNestedSlotRange {
                slot_range: SlotRange::Hotbar
            })
        );

        // Duplicate nested slot inside a shulker box must fail.
        let dup_shulker = NewInventoryItem {
            nested_items: vec![
                sample_item(Some(2), SlotRange::ShulkerBox),
                sample_item(Some(2), SlotRange::ShulkerBox),
            ],
            ..sample_item(Some(1), SlotRange::Hotbar)
        };
        assert_eq!(
            dup_shulker.validate_top_level(4),
            Err(ModelValidationError::DuplicateSlot {
                slot_range: SlotRange::ShulkerBox,
                slot: 2
            })
        );

        // Duplicate top-level slot in batch must fail.
        let batch = vec![
            sample_item(Some(0), SlotRange::Hotbar),
            sample_item(Some(0), SlotRange::Hotbar),
        ];
        assert_eq!(
            NewInventoryItem::validate_top_level_batch(&batch, 4),
            Err(ModelValidationError::DuplicateSlot {
                slot_range: SlotRange::Hotbar,
                slot: 0
            })
        );
    }

    #[test]
    fn item_query_filter_clamps_bounds_escapes_like_and_toggles_sort() {
        let mut filter = ItemQueryFilter {
            item_id_query: Some("  100%_diamond\\axe  ".to_owned()),
            limit: Some(50_000),
            offset: Some(-10),
            ..Default::default()
        };

        assert_eq!(filter.effective_limit(), MAX_QUERY_LIMIT);
        assert_eq!(filter.effective_offset(), 0);
        assert_eq!(
            filter.escaped_item_id_like_pattern().as_deref(),
            Some("%100\\%\\_diamond\\\\axe%")
        );

        // Clicking a new column sets its default order; clicking again toggles it.
        filter.toggle_sort(SortBy::ItemId);
        assert_eq!(filter.sort_by, SortBy::ItemId);
        assert_eq!(filter.sort_order, SortOrder::Asc);
        filter.toggle_sort(SortBy::ItemId);
        assert_eq!(filter.sort_order, SortOrder::Desc);

        filter.item_id_query = Some("   ".to_owned());
        assert_eq!(filter.escaped_item_id_like_pattern(), None);

        filter.min_count = Some(0);
        assert_eq!(
            filter.validate(),
            Err(ModelValidationError::InvalidMinCount { min_count: 0 })
        );
    }

    #[test]
    fn models_serialize_to_json() {
        let now = Utc::now();
        let uuid = Uuid::nil();

        let player = Player {
            uuid,
            last_seen_at: now,
        };
        let snapshot = Snapshot {
            id: 1,
            player_uuid: uuid,
            bucket: "snapshots".to_owned(),
            object_key: "players/0000/1.json".to_owned(),
            etag: Some("abc123".to_owned()),
            captured_at: now,
        };
        let item = InventoryItem {
            id: 10,
            snapshot_id: 1,
            parent_item_id: None,
            slot: Some(0),
            slot_range: SlotRange::Hotbar,
            item_id: "minecraft:diamond_pickaxe".to_owned(),
            count: 1,
        };
        let component = ItemComponent {
            id: 20,
            inventory_item_id: 10,
            component_key: "minecraft:damage".to_owned(),
            component_value: serde_json::json!(12),
        };

        assert!(serde_json::to_string(&player).is_ok());
        assert!(serde_json::to_string(&snapshot).is_ok());
        let item_json = serde_json::to_string(&item).expect("serialize item");
        assert!(item_json.contains("\"slot_range\":\"hotbar\""));
        assert!(serde_json::to_string(&component).is_ok());
    }
}
