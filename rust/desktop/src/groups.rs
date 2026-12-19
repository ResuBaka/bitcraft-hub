use crate::api::{Craft, Output};
use std::collections::{BTreeMap, BTreeSet};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum GroupKey<'a> {
    Item(&'a Output),
    Recipe(i32),
}

#[derive(Default)]
pub struct Group<'a> {
    pub name: String,
    pub tier: Option<i32>,
    pub total: usize,
    pub ready: usize,
    pub queued: usize,
    pub processing: usize,
    pub next_finish: Option<i64>,
    pub stations: BTreeMap<&'a str, &'a str>,
}

pub fn passive(crafts: &[Craft]) -> Vec<Group<'_>> {
    let mut groups = BTreeMap::new();
    for c in crafts.iter().filter(|c| c.kind == "Passive") {
        // One project per distinct output, even when the recipe repeats a stack.
        let mut keys: BTreeSet<_> = c.outputs.iter().map(GroupKey::Item).collect();
        if keys.is_empty() {
            keys.insert(GroupKey::Recipe(c.recipe_id));
        }
        for key in keys {
            let group = groups.entry(key).or_insert_with_key(|k| {
                let (name, tier) = match k {
                    GroupKey::Item(o) => (o.name.clone(), o.tier),
                    GroupKey::Recipe(_) => (c.recipe(), None),
                };
                Group {
                    name,
                    tier,
                    ..Group::default()
                }
            });
            group.total += 1;
            group.stations.insert(&c.building_id, &c.building_name);
            match c.status.as_str() {
                "Complete" => group.ready += 1,
                "Queued" => group.queued += 1,
                "Processing" => {
                    group.processing += 1;
                    if let Some(t) = c.deadline() {
                        group.next_finish = Some(group.next_finish.map_or(t, |prev| prev.min(t)));
                    }
                }
                _ => {}
            }
        }
    }
    groups.into_values().collect()
}
