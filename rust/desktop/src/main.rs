#![forbid(unsafe_code)]

mod activity;
mod api;
mod board;
mod demo;
mod groups;
mod layout;
mod live;
#[cfg(test)]
mod tests;
mod view;

use api::{Api, Player, Reply};
use board::Board;
use rune::{AppSpec, Latest, TextEdit, Tx, Waker};
use std::{collections::HashMap, fs, io, path::PathBuf, time::Duration};

struct State {
    api: Api,
    origin: String,
    preview: bool,
    demo_finished: bool,
    editing: Option<u64>,
    gesture: Option<layout::Gesture>,
    players: Vec<Player>,
    boards: HashMap<u64, Board>,
    query: TextEdit,
    matches: Option<Reply<Vec<Player>>>,
    search_job: Latest<Reply<Vec<Player>>>,
    wake: Option<Waker>,
    now_ms: i64,
    storage_notice: Option<String>,
}

fn watchlist_path() -> io::Result<PathBuf> {
    dirs::config_dir()
        .map(|p| p.join("bitcraft-hub-desktop").join("players.json"))
        .ok_or_else(|| io::Error::other("No user configuration directory"))
}

impl State {
    fn new() -> Self {
        let origin =
            std::env::var("BITCRAFT_API_URL").unwrap_or_else(|_| "http://localhost:8000".into());
        let mut s = Self {
            api: Api::new(&origin),
            origin,
            preview: false,
            demo_finished: false,
            editing: None,
            gesture: None,
            players: vec![],
            boards: HashMap::new(),
            query: TextEdit::new(""),
            matches: None,
            search_job: Latest::default().debounce(Duration::from_millis(250)),
            wake: None,
            now_ms: api::now_ms(),
            storage_notice: None,
        };
        s.load_mode(false);
        s
    }

    fn load_mode(&mut self, preview: bool) {
        self.preview = preview;
        self.clear_search();
        self.storage_notice = None;
        self.players = if preview {
            demo::players().into_iter().take(2).collect()
        } else {
            let saved = watchlist_path()
                .and_then(fs::read)
                .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?));
            match saved {
                Ok(players) => players,
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
                Err(e) => {
                    self.storage_notice = Some(format!("Could not read saved players: {e}"));
                    vec![]
                }
            }
        };
        self.now_ms = if preview {
            demo::SAMPLE_MS
        } else {
            api::now_ms()
        };
        self.demo_finished = false;
        self.editing = None;
        self.gesture = None;
        self.boards.clear();
        for i in 0..self.players.len() {
            self.add_board(self.players[i].entity_id);
        }
    }

    fn persist(&mut self) {
        if self.preview {
            return;
        }
        let save = || -> io::Result<()> {
            let path = watchlist_path()?;
            fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension("tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&self.players)?)?;
            fs::rename(tmp, path)
        };
        self.storage_notice = save()
            .err()
            .map(|e| format!("Could not save tracked players: {e}"));
    }

    fn add_board(&mut self, id: u64) {
        let mut board = Board::default();
        if self.preview {
            board = Board::demo(id, self.now_ms);
        } else if let Some(wake) = &self.wake {
            board.connect(&self.api, &live::endpoint(&self.origin), id, wake);
        }
        self.boards.insert(id, board);
    }

    fn edit_layout(&mut self, change: impl FnOnce(&mut layout::Layout)) {
        if let Some(p) = self
            .players
            .iter_mut()
            .find(|p| Some(p.entity_id) == self.editing)
        {
            change(&mut p.layout);
            self.persist();
        }
    }

    fn refresh(&mut self, id: u64) {
        if let Some(b) = self.boards.get_mut(&id) {
            if self.preview {
                *b = Board::demo(id, self.now_ms);
            } else {
                b.refresh(&self.api, id);
            }
        }
    }

    fn advance_demo(&mut self) {
        if self.demo_finished {
            self.now_ms = demo::SAMPLE_MS;
            self.refresh(101);
            self.demo_finished = false;
        } else {
            self.now_ms = demo::SAMPLE_MS + 120_000;
            for update in demo::FINISH_EVENTS
                .lines()
                .filter_map(|line| live::decode(line, "101"))
            {
                if let Some(b) = self.boards.get_mut(&101) {
                    b.apply(&self.api, 101, update, self.now_ms);
                }
            }
            self.demo_finished = true;
        }
    }

    fn clear_search(&mut self) {
        self.search_job.cancel();
        self.query = TextEdit::new("");
        self.matches = None;
    }

    fn search(&mut self) {
        let query = self.query.text.trim().to_owned();
        self.matches = None;
        if query.is_empty() {
            self.search_job.cancel();
        } else if self.preview {
            self.matches = Some(Ok(demo::players()
                .into_iter()
                .filter(|p| p.username.to_lowercase().contains(&query.to_lowercase()))
                .collect()));
        } else {
            let api = self.api.clone();
            self.search_job.request(query, move |q| api.search(&q));
        }
    }

    fn track(&mut self, player: Player) {
        let id = player.entity_id;
        if !self.players.iter().any(|p| p.entity_id == id) {
            self.players.push(player);
            self.add_board(id);
            self.persist();
        }
        self.clear_search();
    }

    fn remove(&mut self, id: u64) {
        self.players.retain(|p| p.entity_id != id);
        self.boards.remove(&id);
        if self.editing == Some(id) {
            self.editing = None;
            self.gesture = None;
        }
        self.persist();
    }

    fn poll(&mut self, tx: &mut Tx) -> bool {
        let hits = self.search_job.take();
        let mut changed = hits.is_some();
        if let Some(hits) = hits {
            self.matches = Some(hits);
        }
        if !self.preview
            && let Some(wake) = &self.wake
        {
            let now = api::now_ms();
            let tick = now.abs_diff(self.now_ms) >= 500;
            let url = live::endpoint(&self.origin);
            let feed = board::Feed {
                api: &self.api,
                url: &url,
                wake,
            };
            for (&id, b) in &mut self.boards {
                changed |= tick && b.ticking(self.now_ms);
                changed |= b.poll(&feed, id, now, tick, tx);
            }
            if tick {
                self.now_ms = now;
            }
            if self.boards.values().any(|b| b.ticking(now)) {
                tx.wake_after(Duration::from_millis(
                    500u64.saturating_sub(now.abs_diff(self.now_ms)),
                ));
            }
        }
        changed
    }
}

fn main() {
    rune::run(AppSpec::<State> {
        min_size: Some((680.0, 480.0)),
        scenes: &[("demo", |s| s.load_mode(true))],
        setup: Some(|s, wake| {
            s.search_job.set_waker(wake.clone());
            if !s.preview {
                for (&id, b) in &mut s.boards {
                    b.connect(&s.api, &live::endpoint(&s.origin), id, &wake);
                }
            }
            s.wake = Some(wake);
        }),
        poll: Some(|s, _, tx| s.poll(tx)),
        ..AppSpec::new(
            "Bitcraft Hub · Account Overview",
            (960.0, 680.0),
            State::new,
            view::overview,
        )
    });
}
