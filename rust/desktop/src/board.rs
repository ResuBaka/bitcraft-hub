//! A tracked player's runtime; the watchlist owns its lifetime, not the sidebar focus.
use crate::{
    activity::Display,
    api::{Api, Craft, Dashboard, Recipe, Reply},
    demo,
    live::{self, Scope, Update},
};
use rune::{Latest, Tx, Waker};
use std::{collections::HashMap, time::Duration};

#[derive(Default)]
pub struct Board {
    pub snapshot: Option<Dashboard>,
    pub job: Latest<Dashboard>,
    pending: Option<live::DuringFetch>,
    socket: Option<live::Inbox>,
    pub status: &'static str,
    pub display: Display,
    recipe_job: Latest<Reply<Recipe>>,
    recipe_key: Option<(&'static str, i32)>,
    recipes: HashMap<(&'static str, i32), Recipe>,
    detail_scope: Option<Scope>,
    detail_socket: Option<live::Inbox>,
    detail_job: Latest<Detail>,
    owner_patches: Option<live::CraftPatches>,
    detail: Option<Detail>,
    retry_at: Option<i64>,
    retry_delay: i64,
}

enum Detail {
    Crafts(Reply<Vec<Craft>>),
    Health(Reply<Option<i32>>),
    Removed,
}
pub struct Feed<'a> {
    pub api: &'a Api,
    pub url: &'a str,
    pub wake: &'a Waker,
}

impl Board {
    pub fn demo(id: u64, now: i64) -> Self {
        let mut b = Self {
            snapshot: Some(demo::dashboard(id)),
            ..Self::default()
        };
        b.update_display(now);
        b
    }
    pub fn connect(&mut self, api: &Api, url: &str, id: u64, wake: &Waker) {
        self.status = "Connecting…";
        self.job.set_waker(wake.clone());
        self.recipe_job.set_waker(wake.clone());
        self.detail_job.set_waker(wake.clone());
        self.socket = Some(live::subscribe(url.into(), Scope::Player(id), wake.clone()));
        self.fetch(api, id);
    }
    fn fetch(&mut self, api: &Api, id: u64) {
        if let Some(p) = &mut self.pending {
            p.refresh_again = true;
        } else {
            self.pending = Some(Default::default());
            let api = api.clone();
            self.job.request(id, move |id| api.dashboard(id));
        }
    }
    pub fn refresh(&mut self, api: &Api, id: u64) {
        self.fetch(api, id);
        self.fetch_detail(api);
        self.recipe_key = None;
    }
    fn update_display(&mut self, now: i64) {
        if let Some(a) = self
            .snapshot
            .as_ref()
            .and_then(|d| d.activity.as_ref().ok())
        {
            self.display.update(a.current(now), now);
        } else {
            self.display = Default::default();
        }
    }
    pub fn apply(&mut self, api: &Api, id: u64, update: Update, now: i64) {
        match update {
            Update::Live => {
                self.status = "Live";
                self.fetch(api, id);
            }
            Update::Retrying => self.status = "Disconnected · retrying",
            Update::Refresh => self.fetch(api, id),
            Update::Stats(s) => {
                if let Some(p) = &mut self.pending {
                    p.stats = Some(s.clone());
                }
                if let Some(d) = &mut self.snapshot {
                    d.stats = Ok(s);
                }
            }
            Update::Activity(a) => {
                if let Some(p) = &mut self.pending {
                    p.activity = Some(a.clone());
                    p.presence = None;
                    p.walking = None;
                }
                if let Some(d) = &mut self.snapshot {
                    d.activity = Ok(a);
                }
                self.update_display(now);
            }
            Update::Walking(w) => {
                if let Some(p) = &mut self.pending {
                    p.walking = Some(w);
                }
                if let Some(a) = self
                    .snapshot
                    .as_mut()
                    .and_then(|d| d.activity.as_mut().ok())
                {
                    a.walking = w;
                }
                self.update_display(now);
            }
            Update::Presence(signed) => {
                self.fetch(api, id);
                if let Some(p) = &mut self.pending {
                    p.presence = Some(signed);
                }
                if let Some(a) = self
                    .snapshot
                    .as_mut()
                    .and_then(|d| d.activity.as_mut().ok())
                {
                    a.signed_in = signed;
                }
                self.update_display(now);
            }
            Update::Craft(patch) => {
                let applied = self
                    .snapshot
                    .as_mut()
                    .and_then(|d| d.crafts.as_mut().ok())
                    .is_some_and(|cs| patch.apply(cs));
                if let Some(p) = &mut self.pending {
                    p.record(patch);
                } else if !applied {
                    self.fetch(api, id);
                }
            }
            Update::Health(_) => {}
        }
    }
    pub fn project(&self) -> Option<&Craft> {
        let crafts = match self.detail_scope {
            Some(Scope::Owner(_)) => match &self.detail {
                Some(Detail::Crafts(Ok(cs))) => cs,
                _ => return None,
            },
            _ => self.snapshot.as_ref()?.crafts.as_ref().ok()?,
        };
        self.display.current.project(crafts)
    }
    pub fn recipe(&self) -> Option<&Recipe> {
        self.recipes.get(&self.recipe_key?)
    }
    pub fn health(&self) -> Result<i32, &'static str> {
        match &self.detail {
            Some(Detail::Health(Ok(Some(h)))) => Ok(*h),
            Some(Detail::Removed) => Err("Resource no longer present"),
            Some(Detail::Health(Err(_))) => Err("Could not load resource health. Retrying…"),
            Some(Detail::Health(Ok(None))) => Err("Waiting for resource health…"),
            _ if self.detail_scope.is_some() => Err("Loading resource health…"),
            _ => Err("Resource health unavailable"),
        }
    }
    fn fetch_detail(&mut self, api: &Api) {
        self.retry_at = None;
        let api = api.clone();
        match self.detail_scope {
            Some(Scope::Resource(id)) => self
                .detail_job
                .request(id, move |id| Detail::Health(api.health(id))),
            Some(Scope::Owner(id)) => {
                self.owner_patches.get_or_insert_with(Default::default);
                self.detail_job
                    .request(id, move |id| Detail::Crafts(api.crafts(id)));
            }
            _ => (),
        }
    }
    fn details(&mut self, feed: &Feed, id: u64, now: i64, tx: &mut Tx) -> bool {
        let api = feed.api;
        let c = &self.display.current;
        let recipe = c.kind.zip(c.recipe);
        if self.recipe_key != recipe {
            self.recipe_job.cancel();
            self.recipe_key = recipe;
            if let Some(key) = recipe
                && !self.recipes.contains_key(&key)
            {
                let api = api.clone();
                self.recipe_job
                    .request(key, move |(kind, id)| api.recipe(kind, id));
            }
        }
        let scope = match c.kind {
            Some("craft") => c.owner.filter(|owner| *owner != id).map(Scope::Owner),
            Some("gather") => c
                .target
                .as_ref()
                .and_then(|t| t.parse().ok())
                .map(Scope::Resource),
            _ => None,
        };
        if self.detail_scope != scope {
            self.detail_scope = scope;
            self.detail_socket =
                scope.map(|s| live::subscribe(feed.url.into(), s, feed.wake.clone()));
            self.detail_job.cancel();
            self.owner_patches = None;
            self.detail = None;
            self.retry_delay = 1500;
            self.fetch_detail(api);
        }
        let mut changed = false;
        if let Some(Ok(r)) = self.recipe_job.take()
            && let Some(key) = recipe
        {
            self.recipes.insert(key, r);
            changed = true;
        }
        if let Some(mut d) = self.detail_job.take() {
            if let Detail::Crafts(cs) = &mut d
                && let Some(p) = self.owner_patches.take()
                && p.replay(cs)
            {
                self.fetch_detail(api);
            }
            if matches!(d, Detail::Health(Ok(None) | Err(_))) {
                self.retry_at = Some(now + self.retry_delay);
                self.retry_delay = (self.retry_delay * 2).min(15_000);
            } else {
                self.retry_delay = 1500;
            }
            self.detail = Some(d);
            changed = true;
        }
        for _ in 0..64 {
            let Some(event) = self.detail_socket.as_mut().and_then(|s| s.try_recv().ok()) else {
                break;
            };
            match event {
                Update::Health(h) => {
                    self.detail_job.cancel();
                    self.retry_at = None;
                    self.retry_delay = 1500;
                    self.detail = Some(h.map_or(Detail::Removed, |h| Detail::Health(Ok(Some(h)))));
                }
                Update::Craft(p) => {
                    let applied = if let Some(Detail::Crafts(Ok(cs))) = &mut self.detail {
                        p.apply(cs)
                    } else {
                        false
                    };
                    if let Some(patches) = &mut self.owner_patches {
                        patches.record(p);
                    } else if !applied {
                        self.fetch_detail(api);
                    }
                }
                Update::Live | Update::Refresh => self.fetch_detail(api),
                _ => continue,
            }
            changed = true;
        }
        if self.detail_socket.as_ref().is_some_and(|s| !s.is_empty()) {
            tx.request_poll();
        }
        if let Some(at) = self.retry_at {
            if at <= now {
                self.fetch_detail(api);
            } else {
                tx.wake_after(Duration::from_millis((at - now) as u64));
            }
        }
        changed
    }
    pub fn poll(&mut self, feed: &Feed, id: u64, now: i64, tick: bool, tx: &mut Tx) -> bool {
        let api = feed.api;
        let mut changed = false;
        if let Some(mut d) = self.job.take() {
            let again = self.pending.take().is_some_and(|p| p.finish(&mut d));
            if d.activity.is_err()
                && let Some(Ok(a)) = self.snapshot.as_ref().map(|d| &d.activity)
            {
                d.activity = Ok(a.clone());
            }
            self.snapshot = Some(d);
            self.update_display(now);
            if again {
                self.fetch(api, id);
            }
            changed = true;
        }
        for _ in 0..64 {
            let Some(event) = self.socket.as_mut().and_then(|s| s.try_recv().ok()) else {
                break;
            };
            self.apply(api, id, event, now);
            changed = true;
        }
        if self.socket.as_ref().is_some_and(|s| !s.is_empty()) {
            tx.request_poll();
        }
        if tick {
            self.update_display(now);
        }
        self.details(feed, id, now, tx) || changed
    }
    pub fn ticking(&self, now: i64) -> bool {
        self.display.ticking()
            || self.snapshot.as_ref().is_some_and(|d| {
                d.activity.as_ref().is_ok_and(|a| a.ticking(now))
                    || d.crafts
                        .iter()
                        .flatten()
                        .filter_map(|c| c.deadline())
                        .any(|t| t > now)
            })
    }
}
