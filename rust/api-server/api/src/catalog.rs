//! Item and cargo workers publish independently. Each reader takes one coherent
//! pair of tables and releases the lock before scanning or resolving pockets.
use entity::{cargo_desc, item_desc};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

pub(crate) type Rows<M> = HashMap<i32, Arc<M>>;

#[derive(Default)]
pub(crate) struct Catalog {
    current: RwLock<Arc<Descriptions>>,
    writers: Mutex<()>,
    pub(crate) responses: crate::catalog_http::ResponseCache,
}

#[derive(Default)]
pub(crate) struct Descriptions {
    pub(crate) items: Arc<Rows<item_desc::Model>>,
    pub(crate) cargo: Arc<Rows<cargo_desc::Model>>,
    metadata: OnceLock<Metadata>,
    visible_items: OnceLock<Arc<Rows<item_desc::Model>>>,
    listing: OnceLock<Vec<crate::items_and_cargo::ItemCargo>>,
}

#[derive(Default)]
pub(crate) struct Metadata {
    pub(crate) item_tags: BTreeSet<String>,
    pub(crate) cargo_tags: BTreeSet<String>,
    pub(crate) item_tiers: BTreeSet<i64>,
    pub(crate) cargo_tiers: BTreeSet<i64>,
}

impl Descriptions {
    pub(crate) fn visible_items(&self) -> &Arc<Rows<item_desc::Model>> {
        self.visible_items.get_or_init(|| {
            Arc::new(
                self.items
                    .iter()
                    .filter(|(_, item)| item.item_list_id <= 0)
                    .map(|(&id, item)| (id, Arc::clone(item)))
                    .collect(),
            )
        })
    }

    pub(crate) fn listing(&self) -> &[crate::items_and_cargo::ItemCargo] {
        use crate::items_and_cargo::ItemCargo;
        self.listing.get_or_init(|| {
            let items = self.visible_items().values().cloned().map(ItemCargo::Item);
            let cargo = self.cargo.values().cloned().map(ItemCargo::Cargo);
            let mut rows: Vec<_> = items.chain(cargo).collect();
            rows.sort_unstable_by_key(ItemCargo::sort_key);
            rows
        })
    }

    pub(crate) fn metadata(&self) -> &Metadata {
        self.metadata.get_or_init(|| {
            let mut meta = Metadata::default();
            for item in self.items.values() {
                if !meta.item_tags.contains(&item.tag) {
                    meta.item_tags.insert(item.tag.clone());
                }
                meta.item_tiers.insert(i64::from(item.tier));
            }
            for cargo in self.cargo.values() {
                if !meta.cargo_tags.contains(&cargo.tag) {
                    meta.cargo_tags.insert(cargo.tag.clone());
                }
                meta.cargo_tiers.insert(i64::from(cargo.tier));
            }
            meta
        })
    }
}

impl Catalog {
    pub(crate) fn snapshot(&self) -> Arc<Descriptions> {
        Arc::clone(&self.current.read())
    }

    pub(crate) fn replace(&self, items: Rows<item_desc::Model>, cargo: Rows<cargo_desc::Model>) {
        self.publish(|next| {
            next.items = Arc::new(items);
            next.cargo = Arc::new(cargo);
        });
    }

    pub(crate) fn replace_items(&self, items: Rows<item_desc::Model>) {
        self.publish(|next| next.items = Arc::new(items));
    }

    pub(crate) fn replace_cargo(&self, cargo: Rows<cargo_desc::Model>) {
        self.publish(|next| next.cargo = Arc::new(cargo));
    }

    fn publish(&self, change: impl FnOnce(&mut Descriptions)) {
        // Serialize the two writers, not the readers. Copying a changed table's
        // IDs and Arc handles, metadata invalidation and reclamation stay off
        // the publication lock. Unchanged rows share their allocation.
        let _writer = self.writers.lock();
        let current = self.snapshot();
        let mut next = Descriptions {
            items: Arc::clone(&current.items),
            cargo: Arc::clone(&current.cargo),
            metadata: OnceLock::new(),
            visible_items: OnceLock::new(),
            listing: OnceLock::new(),
        };
        change(&mut next);
        if !Arc::ptr_eq(&next.items, &current.items) || !Arc::ptr_eq(&next.cargo, &current.cargo) {
            *self.current.write() = Arc::new(next);
            self.responses.clear();
        }
    }

    pub(crate) fn upsert_item(&self, item: item_desc::Model) {
        self.publish(|next| update(&mut next.items, item.id, Some(item)));
    }

    pub(crate) fn upsert_cargo(&self, cargo: cargo_desc::Model) {
        self.publish(|next| update(&mut next.cargo, cargo.id, Some(cargo)));
    }

    pub(crate) fn remove_item(&self, id: i32) {
        self.publish(|next| update(&mut next.items, id, None));
    }

    pub(crate) fn remove_cargo(&self, id: i32) {
        self.publish(|next| update(&mut next.cargo, id, None));
    }
}

fn update<M: PartialEq>(rows: &mut Arc<Rows<M>>, id: i32, model: Option<M>) {
    if rows.get(&id).map(Arc::as_ref) == model.as_ref() {
        return;
    }
    let rows = Arc::make_mut(rows);
    match model {
        Some(model) => {
            rows.insert(id, Arc::new(model));
        }
        None => {
            rows.remove(&id);
        }
    }
}

/// A reconnect usually sends the same descriptions as the startup load.
pub(crate) fn reuse<M: PartialEq + Clone>(rows: &Rows<M>, id: i32, model: &M) -> Arc<M> {
    match rows.get(&id) {
        Some(old) if old.as_ref() == model => Arc::clone(old),
        _ => Arc::new(model.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::resolution_tests::{cargo_description, item_description};

    #[test]
    fn readers_keep_their_rows_and_metadata_across_concurrent_table_updates() {
        let catalog = Catalog::default();
        let mut item = item_description();
        item.tag = "old".into();
        catalog.replace([(item.id, Arc::new(item.clone()))].into(), Rows::new());
        let before = catalog.snapshot();
        assert!(before.metadata().item_tags.contains("old"));
        catalog.upsert_item(item.clone());
        assert!(Arc::ptr_eq(&before, &catalog.snapshot()));

        item.tag = "new".into();
        item.tier = 3;
        let mut cargo = cargo_description();
        cargo.tag = "cargo".into();
        std::thread::scope(|scope| {
            scope.spawn(|| catalog.upsert_item(item));
            scope.spawn(|| catalog.replace_cargo([(cargo.id, Arc::new(cargo))].into()));
        });
        let after = catalog.snapshot();
        assert_eq!(before.items[&1].tag, "old");
        assert!(before.cargo.is_empty());
        assert_eq!(before.metadata().item_tiers, BTreeSet::from([1]));
        assert_eq!(after.items[&1].tag, "new");
        assert_eq!(after.metadata().item_tiers, BTreeSet::from([3]));
        assert_eq!(after.metadata().item_tags, BTreeSet::from(["new".into()]));
        assert!(after.metadata().cargo_tags.contains("cargo"));

        catalog.replace_items(Rows::new());
        let empty = catalog.snapshot();
        assert!(empty.items.is_empty() && empty.metadata().item_tags.is_empty());
        assert!(Arc::ptr_eq(&after.cargo, &empty.cargo));
        assert_eq!(after.items[&1].tag, "new");
    }
}
