//! Short-lived metadata cache.
//!
//! Explorer is extremely chatty: opening one folder triggers dozens of
//! attribute queries, plus probes for files that usually do not exist
//! (desktop.ini, thumbs.db, autorun.inf, ...). Every probe would otherwise be
//! a network round trip, so we cache both positive and negative results and
//! answer "does X exist" from a cached parent listing whenever we can.
//! Keys are paths relative to the mount root ("" = root, "a/b" = child).

use crate::remote::{DirEntry, Meta};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_ATTRS: usize = 50_000;
const MAX_DIRS: usize = 2_000;

pub struct MetaCache {
    ttl: Duration,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// `None` = known not to exist.
    attrs: HashMap<String, (Instant, Option<Meta>)>,
    dirs: HashMap<String, (Instant, Arc<Vec<DirEntry>>)>,
}

pub enum Lookup {
    Hit(Meta),
    Missing,
    Unknown,
}

pub fn parent_of(rel: &str) -> (&str, &str) {
    match rel.rfind('/') {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel),
    }
}

impl MetaCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn lookup(&self, rel: &str) -> Lookup {
        let now = Instant::now();
        let inner = self.inner.lock();
        if let Some((t, m)) = inner.attrs.get(rel)
            && now.duration_since(*t) < self.ttl
        {
            return match m {
                Some(m) => Lookup::Hit(*m),
                None => Lookup::Missing,
            };
        }
        if !rel.is_empty() {
            let (parent, name) = parent_of(rel);
            if let Some((t, list)) = inner.dirs.get(parent)
                && now.duration_since(*t) < self.ttl
            {
                return match list.iter().find(|e| e.name == name) {
                    Some(e) => Lookup::Hit(e.meta),
                    None => Lookup::Missing,
                };
            }
        }
        Lookup::Unknown
    }

    pub fn put(&self, rel: &str, meta: Option<Meta>) {
        let mut inner = self.inner.lock();
        if inner.attrs.len() >= MAX_ATTRS {
            let ttl = self.ttl;
            let now = Instant::now();
            inner.attrs.retain(|_, (t, _)| now.duration_since(*t) < ttl);
            if inner.attrs.len() >= MAX_ATTRS {
                inner.attrs.clear();
            }
        }
        inner.attrs.insert(rel.to_string(), (Instant::now(), meta));
    }

    pub fn listing(&self, rel: &str) -> Option<Arc<Vec<DirEntry>>> {
        let inner = self.inner.lock();
        inner
            .dirs
            .get(rel)
            .filter(|(t, _)| t.elapsed() < self.ttl)
            .map(|(_, l)| l.clone())
    }

    pub fn put_listing(&self, rel: &str, list: Arc<Vec<DirEntry>>) {
        let mut inner = self.inner.lock();
        if inner.dirs.len() >= MAX_DIRS {
            let ttl = self.ttl;
            let now = Instant::now();
            inner.dirs.retain(|_, (t, _)| now.duration_since(*t) < ttl);
            if inner.dirs.len() >= MAX_DIRS {
                inner.dirs.clear();
            }
        }
        // Children's attributes are answered from the listing itself, so drop
        // any stale per-path entries instead of duplicating them.
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        for e in list.iter() {
            inner.attrs.remove(&format!("{prefix}{}", e.name));
        }
        inner.dirs.insert(rel.to_string(), (Instant::now(), list));
    }

    /// Forget a path and its parent listing (after create/delete/write/rename).
    pub fn invalidate(&self, rel: &str) {
        let mut inner = self.inner.lock();
        inner.attrs.remove(rel);
        inner.dirs.remove(rel);
        inner.dirs.remove(parent_of(rel).0);
    }

    /// Forget everything below (and including) a directory, e.g. after a rename.
    pub fn invalidate_tree(&self, rel: &str) {
        let mut inner = self.inner.lock();
        let prefix = format!("{rel}/");
        inner
            .attrs
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        inner
            .dirs
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        inner.dirs.remove(parent_of(rel).0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(size: u64) -> Meta {
        Meta {
            is_dir: false,
            size,
            mtime: 0,
            atime: 0,
            perms: 0o644,
        }
    }

    #[test]
    fn negative_lookup_from_listing() {
        let c = MetaCache::new(Duration::from_secs(60));
        c.put_listing(
            "docs",
            Arc::new(vec![DirEntry {
                name: "a.txt".into(),
                meta: meta(3),
            }]),
        );
        assert!(matches!(c.lookup("docs/a.txt"), Lookup::Hit(m) if m.size == 3));
        assert!(matches!(c.lookup("docs/desktop.ini"), Lookup::Missing));
        assert!(matches!(c.lookup("other/x"), Lookup::Unknown));
        c.invalidate("docs/a.txt");
        assert!(matches!(c.lookup("docs/a.txt"), Lookup::Unknown));
    }

    #[test]
    fn expiry() {
        let c = MetaCache::new(Duration::from_millis(0));
        c.put("x", Some(meta(1)));
        assert!(matches!(c.lookup("x"), Lookup::Unknown));
    }

    #[test]
    fn tree_invalidation() {
        let c = MetaCache::new(Duration::from_secs(60));
        c.put("a/b/c", Some(meta(1)));
        c.put("a/bc", Some(meta(1)));
        c.invalidate_tree("a/b");
        assert!(matches!(c.lookup("a/b/c"), Lookup::Unknown));
        assert!(matches!(c.lookup("a/bc"), Lookup::Hit(_)));
    }
}
