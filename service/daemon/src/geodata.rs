//! Read-only, paged DAT browsing. Parsing/search run on one lazy worker, never
//! under the networking coordinator lock. One file, one bounded GeoIP group and eight pages.
mod ip;
use crate::resources::{dat, fields, MAX};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::Read,
    ops::Range,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::UNIX_EPOCH,
};
use wayrill_protocol::{ApiError, Result};

// A query pages one group. The 128 MiB DAT limit bounds the complete file.
const MAX_GROUP_RECORDS: usize = 4_000_000;

fn invalid(message: &str) -> ApiError {
    ApiError::new("RESOURCE_INVALID", message)
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Query {
    #[serde(default)]
    pub track: bool,
    pub file: String,
    pub kind: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub inverse: bool,
    #[serde(default)]
    pub cidr: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "page_size")]
    pub limit: usize,
}
fn page_size() -> usize {
    100
}
impl Query {
    pub fn validate(&self) -> Result<()> {
        if !crate::resources::valid_name(&self.file)
            || !["geosite", "geoip"].contains(&self.kind.as_str())
            || self.group.len() > 128
            || self.attributes.len() > 256
            || self
                .attributes
                .iter()
                .any(|a| a.is_empty() || a.len() > 128 || a.contains(['@', ':', '\n', '\r', '\0']))
            || self.cidr.len() > 256
            || self.query.len() > 256
            || (!self.domain.is_empty()
                && (self.kind != "geosite"
                    || !self.group.is_empty()
                    || !self.attributes.is_empty()
                    || !self.query.is_empty()))
            || self.offset > MAX_GROUP_RECORDS
            || !(1..=100).contains(&self.limit)
            || (self.group.is_empty() && !self.attributes.is_empty())
            || (self.kind == "geoip" && !self.attributes.is_empty())
            || (self.kind == "geosite" && (self.inverse || !self.cidr.is_empty()))
            || (!self.cidr.is_empty() && !self.group.is_empty())
            || (self.inverse && self.group.is_empty() && self.cidr.is_empty())
        {
            return Err(invalid("Invalid resource browser request."));
        }
        if !self.domain.is_empty() {
            let domain = wayrill_protocol::companion::normalize_host(&self.domain)?;
            if domain.parse::<std::net::IpAddr>().is_ok() {
                return Err(invalid("Choose a hostname for GeoSite lookup."));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    file: String,
    kind: String,
    bytes: u64,
    modified: u128,
    generation: u64,
}
fn stamp(root: &Path, q: &Query, generation: u64) -> Result<Stamp> {
    if !q.cidr.is_empty() {
        return Ok(Stamp {
            file: String::new(),
            kind: q.kind.clone(),
            bytes: 0,
            modified: 0,
            generation: 0,
        });
    }
    let m = fs::symlink_metadata(root.join(&q.file)).map_err(|_| {
        invalid("This resource file is not installed. Update it in Resource files.")
    })?;
    if !m.is_file() || m.file_attributes() & 0x400 != 0 || m.len() == 0 || m.len() > MAX as u64 {
        return Err(invalid(
            "Resource files must be regular DAT files, at most 128 MiB.",
        ));
    }
    Ok(Stamp {
        file: q.file.clone(),
        kind: q.kind.clone(),
        bytes: m.len(),
        modified: m
            .modified()
            .map_err(|_| invalid("Cannot inspect resource file."))?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        generation,
    })
}

fn changed() -> ApiError {
    ApiError::new(
        "RESOURCE_CHANGED",
        "Resource data changed. Retry the lookup.",
    )
}

fn check_stopped(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(invalid("Resource browsing stopped."));
    }
    Ok(())
}
struct Group {
    range: Range<usize>,
    count: usize,
    attributes: BTreeSet<String>,
}
impl Group {
    // Keep only the encoded group span. Large presets repeat millions of
    // domains across groups, but only the selected group needs to be decoded.
    fn records<'a>(&self, data: &'a [u8]) -> impl Iterator<Item = Result<&'a [u8]>> {
        fields(&data[self.range.clone()]).filter_map(|field| match field {
            Ok((2, 2, record, _)) => Some(Ok(record)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
    }
}
struct Index {
    data: Vec<u8>,
    groups: BTreeMap<String, Group>,
    stamp: Stamp,
    // Group offsets are unique within this immutable file generation.
    active: Option<(usize, ip::Ranges)>,
}
fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| invalid("Invalid UTF-8 in resource data."))
}
fn attributes(record: &[u8]) -> Result<BTreeSet<String>> {
    let mut result = BTreeSet::new();
    for field in fields(record) {
        let (n, w, data, _) = field?;
        if n != 3 {
            continue;
        }
        if w != 2 {
            return Err(invalid("Invalid GeoSite attribute."));
        }
        let mut name = None;
        for f in fields(data) {
            let (n, w, key, _) = f?;
            if n == 1 {
                let key = text(key)?;
                if w != 2
                    || key.is_empty()
                    || key.len() > 128
                    || key.contains(['@', ':', '\n', '\r'])
                {
                    return Err(invalid("Invalid GeoSite attribute name."));
                }
                name = Some(key.to_owned());
            }
        }
        if let Some(name) = name {
            result.insert(name);
        }
    }
    Ok(result)
}
fn domain_entry(record: &[u8], stop: &AtomicBool) -> Result<String> {
    let (value, number) = dat::record(record, "geosite", || check_stopped(stop))?;
    let prefix = match number {
        0 => "keyword",
        1 => "regexp",
        2 => "domain",
        3 => "full",
        _ => return Err(invalid("Unknown GeoSite match type.")),
    };
    Ok(format!("{prefix}:{}", text(value)?))
}
impl Index {
    fn load(root: &Path, q: &Query, key: Stamp, stop: &AtomicBool) -> Result<Self> {
        let mut data = Vec::with_capacity(usize::try_from(key.bytes).unwrap_or(0));
        let mut file = File::open(root.join(&q.file))
            .map_err(|_| invalid("Cannot read resource file."))?
            .take(MAX as u64 + 1);
        let mut chunk = [0; 64 * 1024];
        loop {
            check_stopped(stop)?;
            let n = file
                .read(&mut chunk)
                .map_err(|_| invalid("Cannot read resource file."))?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        if stamp(root, q, key.generation)? != key {
            return Err(changed());
        }
        let mut groups = BTreeMap::new();
        let mut count = 0;
        let mut names = BTreeSet::new();
        dat::scan(
            &data,
            &q.kind,
            || check_stopped(stop),
            |item| {
                match item {
                    dat::Item::Record(record) => {
                        count += 1;
                        if count > MAX_GROUP_RECORDS {
                            return Err(invalid("Resource group has too many records."));
                        }
                        if q.kind == "geosite" {
                            names.extend(attributes(record)?);
                            if names.len() > 256 {
                                return Err(invalid(
                                    "Resource group has too many attribute names.",
                                ));
                            }
                        }
                    }
                    dat::Item::EndGroup { code, encoded } => {
                        let start = encoded.as_ptr().addr() - data.as_ptr().addr();
                        let group = Group {
                            range: start..start + encoded.len(),
                            count: std::mem::take(&mut count),
                            attributes: std::mem::take(&mut names),
                        };
                        if code.contains(['@', ':', '\n', '\r'])
                            || groups.len() >= 65536
                            || groups.insert(code.to_ascii_lowercase(), group).is_some()
                        {
                            return Err(invalid(
                                "Resource dataset contains invalid or duplicate group names.",
                            ));
                        }
                    }
                }
                Ok(())
            },
        )?;
        check_stopped(stop)?;
        Ok(Self {
            data,
            groups,
            stamp: key,
            active: None,
        })
    }
    fn page(&mut self, q: &Query, stop: &AtomicBool) -> Result<Value> {
        check_stopped(stop)?;
        let needle = q.query.to_lowercase();
        let mut rows = Vec::new();
        let mut total = 0;
        let group = if q.group.is_empty() {
            None
        } else {
            Some(
                self.groups
                    .get(&q.group.to_ascii_lowercase())
                    .ok_or_else(|| invalid("This group is no longer in the selected file."))?,
            )
        };
        if let Some(g) = group {
            if q.kind == "geoip" {
                let id = g.range.start;
                let mut page = if let Some((_, ranges)) =
                    self.active.as_ref().filter(|(group, _)| *group == id)
                {
                    ranges.page(q, stop)?
                } else {
                    self.active = None;
                    let prefixes = g.records(&self.data).map(|record| {
                        let (bytes, bits) = dat::record(record?, "geoip", || check_stopped(stop))?;
                        ip::Prefix::from_bytes(bytes, bits)
                    });
                    let ranges = ip::Ranges::prepare(prefixes, stop)?;
                    let page = ranges.page(q, stop)?;
                    check_stopped(stop)?;
                    self.active = ranges.into_cache().map(|ranges| (id, ranges));
                    page
                };
                page["version"] = json!(format!(
                    "{}:{}:{}",
                    self.stamp.bytes, self.stamp.modified, self.stamp.generation
                ));
                page["group"] = json!({"count":g.count,"attributes":[],"inverse":q.inverse});
                return Ok(page);
            }
            let required: Vec<_> = q.attributes.iter().map(|a| a.to_lowercase()).collect();
            let unfiltered = required.is_empty() && needle.is_empty();
            for (i, record) in g.records(&self.data).enumerate() {
                if i.is_multiple_of(1024) {
                    check_stopped(stop)?;
                }
                let record = record?;
                if unfiltered && i < q.offset {
                    continue;
                }
                if !required.is_empty() {
                    let present = attributes(record)?;
                    if !required.iter().all(|a| present.contains(a)) {
                        continue;
                    }
                }
                let value = domain_entry(record, stop)?;
                if !needle.is_empty() && !value.to_lowercase().contains(&needle) {
                    continue;
                }
                if (unfiltered || total >= q.offset) && rows.len() < q.limit {
                    rows.push(json!({"value":if value.len()<=4096 {Some(&value)}else{None},"preview":value.chars().take(4096).collect::<String>()}));
                    if unfiltered && rows.len() == q.limit {
                        break;
                    }
                }
                total += 1;
            }
            if unfiltered {
                total = g.count;
            }
        } else {
            for (i, (code, g)) in self.groups.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check_stopped(stop)?;
                }
                if !code.to_lowercase().contains(&needle) {
                    continue;
                }
                if total >= q.offset && rows.len() < q.limit {
                    rows.push(json!({"code":code,"count":g.count}))
                }
                total += 1;
            }
        }
        let key = &self.stamp;
        Ok(
            json!({"ready":true,"version":format!("{}:{}:{}",key.bytes,key.modified,key.generation),"total":total,"offset":q.offset,"limit":q.limit,"rows":rows,"group":group.map(|g|json!({"count":g.count,"attributes":g.attributes,"inverse":q.inverse}))}),
        )
    }
}
enum Phase {
    Queued,
    Running(Arc<AtomicBool>),
    Complete(Result<Value>),
}

struct Page {
    job: String,
    query: Query,
    stamp: Stamp,
    phase: Phase,
}

struct Work {
    job: String,
    query: Query,
    stamp: Stamp,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    closed: bool,
    pages: VecDeque<Page>,
}

impl Queue {
    fn start_next(&mut self) -> Option<Work> {
        let page = self
            .pages
            .iter_mut()
            .find(|page| matches!(page.phase, Phase::Queued))?;
        let stop = Arc::new(AtomicBool::new(false));
        page.phase = Phase::Running(stop.clone());
        Some(Work {
            job: page.job.clone(),
            query: page.query.clone(),
            stamp: page.stamp.clone(),
            stop,
        })
    }

    fn complete(&mut self, job: &str, result: Result<Value>) {
        if let Some(page) = self.pages.iter_mut().find(|page| page.job == job) {
            page.phase = Phase::Complete(result);
        }
    }

    fn retire(&mut self, index: usize) {
        if let Phase::Running(stop) = self.pages.remove(index).unwrap().phase {
            stop.store(true, Ordering::Relaxed);
        }
    }

    fn tracked(&self, job: &str) -> Option<usize> {
        self.pages
            .iter()
            .position(|page| page.query.track && page.job == job)
    }

    fn reply(&mut self, index: usize) -> Result<Value> {
        match &self.pages[index].phase {
            Phase::Complete(Ok(page)) => Ok(page.clone()),
            Phase::Complete(Err(error)) => {
                let error = error.clone();
                self.retire(index);
                Err(error)
            }
            _ => Ok(json!({"ready":false})),
        }
    }
}

pub struct Browser {
    root: PathBuf,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Browser {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            queue: Arc::default(),
            worker: None,
        }
    }
    pub fn shutdown(&mut self) {
        let (queue, wake) = self.queue.as_ref();
        {
            let mut queue = queue.lock().unwrap();
            queue.closed = true;
            while !queue.pages.is_empty() {
                queue.retire(0);
            }
        }
        wake.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    pub fn browse(&mut self, q: Query, generation: u64) -> Result<Value> {
        q.validate()?;
        let key = stamp(&self.root, &q, generation)?;
        let (queue, wake) = self.queue.as_ref();
        let mut queue = queue.lock().unwrap();
        if queue.closed {
            return Err(invalid("Resource browsing stopped."));
        }
        // A tracked request owns its pending work. Completed pages can be reused.
        if let Some(i) = queue.pages.iter().position(|page| {
            page.query == q
                && page.stamp == key
                && (!q.track || matches!(page.phase, Phase::Complete(Ok(_))))
        }) {
            return queue.reply(i);
        }
        if queue.pages.len() >= 8 {
            let i = queue
                .pages
                .iter()
                .position(|page| matches!(page.phase, Phase::Complete(_)))
                .ok_or_else(|| ApiError::new("BUSY", "Resource browser is busy. Retry shortly."))?;
            queue.retire(i);
        }
        if self.worker.is_none() {
            let work = self.queue.clone();
            let root = self.root.clone();
            self.worker = Some(
                thread::Builder::new()
                    .name("wayrill-geodata".into())
                    .spawn(move || {
                        let (queue, wake) = work.as_ref();
                        let mut index: Option<Index> = None;
                        loop {
                            let page = {
                                let mut queue = wake
                                    .wait_while(queue.lock().unwrap(), |queue| {
                                        !queue.closed
                                            && !queue
                                                .pages
                                                .iter()
                                                .any(|page| matches!(page.phase, Phase::Queued))
                                    })
                                    .unwrap();
                                if queue.closed {
                                    return;
                                }
                                queue.start_next().unwrap()
                            };
                            let result =
                                load_page(&root, &page.query, &page.stamp, &mut index, &page.stop);
                            queue.lock().unwrap().complete(&page.job, result);
                        }
                    })
                    .map_err(|_| invalid("Cannot start the resource browser."))?,
            );
        }
        let job = crate::tun::random_id()?;
        let reply = if q.track {
            json!({"ready":false,"job":job})
        } else {
            json!({"ready":false})
        };
        queue.pages.push_back(Page {
            job,
            query: q,
            stamp: key,
            phase: Phase::Queued,
        });
        drop(queue);
        wake.notify_one();
        Ok(reply)
    }

    pub fn read(&self, job: &str, generation: impl FnOnce(&str) -> u64) -> Result<Value> {
        let expired = || {
            ApiError::new(
                "RESOURCE_BROWSE_EXPIRED",
                "This resource lookup is no longer available.",
            )
        };
        let query = {
            let queue = self.queue.0.lock().unwrap();
            let i = queue.tracked(job).ok_or_else(expired)?;
            queue.pages[i].query.clone()
        };
        // A lookup can finish or be cancelled during the filesystem check.
        // Resolve its ticket again rather than reusing an old queue index.
        let latest = stamp(&self.root, &query, generation(&query.file));
        let mut queue = self.queue.0.lock().unwrap();
        let i = queue.tracked(job).ok_or_else(expired)?;
        match latest {
            Ok(stamp) if stamp == queue.pages[i].stamp => queue.reply(i),
            other => {
                queue.retire(i);
                Err(other.err().unwrap_or_else(changed))
            }
        }
    }

    pub fn cancel(&self, job: &str) {
        let mut queue = self.queue.0.lock().unwrap();
        if let Some(i) = queue.tracked(job) {
            queue.retire(i);
        }
    }
}

fn load_page(
    root: &Path,
    q: &Query,
    key: &Stamp,
    index: &mut Option<Index>,
    stop: &AtomicBool,
) -> Result<Value> {
    check_stopped(stop)?;
    let result = if !q.domain.is_empty() {
        crate::routing_diagnostics::geosite(root, &q.file, &q.domain, q.offset, q.limit, stop)?
    } else if !q.cidr.is_empty() {
        ip::Ranges::prepare([ip::Prefix::parse(&q.cidr)], stop)?.page(q, stop)?
    } else {
        if index.as_ref().is_none_or(|i| i.stamp != *key) {
            *index = None;
            *index = Some(Index::load(root, q, key.clone(), stop)?);
        }
        index.as_mut().unwrap().page(q, stop)?
    };
    if stamp(root, q, key.generation)? != *key {
        return Err(changed());
    }
    Ok(result)
}
impl Drop for Browser {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    fn wire(n: u8, data: &[u8]) -> Vec<u8> {
        let mut result = vec![(n << 3) | 2];
        let mut size = data.len();
        loop {
            let b = size.to_le_bytes()[0] & 127;
            size >>= 7;
            result.push(if size > 0 { b | 128 } else { b });
            if size == 0 {
                break;
            }
        }
        result.extend(data);
        result
    }
    fn domain(kind: u8, value: &str, attr: &str) -> Vec<u8> {
        let mut record = vec![8, kind];
        record.extend(wire(2, value.as_bytes()));
        if !attr.is_empty() {
            record.extend(wire(3, &wire(1, attr.as_bytes())))
        }
        record
    }
    fn dataset(kind: &str) -> Vec<u8> {
        let mut group = wire(1, b"TEST");
        if kind == "geosite" {
            for (kind, value, attr) in [
                (0, "contains", ""),
                (1, ".*\\.test$", ""),
                (2, "example.test", "cn"),
                (3, "host.test", "CN"),
            ] {
                let mut record = domain(kind, value, attr);
                if value == "example.test" {
                    record.extend(wire(3, &wire(1, b"ads")));
                }
                group.extend(wire(2, &record))
            }
        } else {
            let mut ip = wire(1, &[1, 2, 3, 4]);
            ip.extend([16, 24]);
            group.extend(wire(2, &ip));
            let mut ip = wire(1, &Ipv6Addr::LOCALHOST.octets());
            ip.extend([16, 128, 1]);
            group.extend(wire(2, &ip));
        }
        wire(1, &group)
    }
    pub(super) fn query(kind: &str) -> Query {
        Query {
            track: false,
            file: format!("{kind}.dat"),
            kind: kind.into(),
            group: String::new(),
            attributes: Vec::new(),
            inverse: false,
            cidr: String::new(),
            query: String::new(),
            domain: String::new(),
            offset: 0,
            limit: 100,
        }
    }

    #[test]
    fn cancelling_one_lookup_retires_only_its_work_and_skips_queued_searches() {
        let mut query = query("geoip");
        query.track = true;
        query.cidr = "192.0.2.0/24".into();
        let key = stamp(Path::new(""), &query, 0).unwrap();
        let mut queue = Queue::default();
        for job in ["running", "superseded", "current"] {
            queue.pages.push_back(Page {
                job: job.into(),
                query: query.clone(),
                stamp: key.clone(),
                phase: Phase::Queued,
            });
        }
        let running = queue.start_next().unwrap();
        queue.retire(queue.tracked("superseded").unwrap());
        assert!(!running.stop.load(Ordering::Relaxed));
        queue.retire(queue.tracked(&running.job).unwrap());
        assert!(running.stop.load(Ordering::Relaxed));
        queue.complete(&running.job, Ok(json!({"ready":true,"total":999})));
        let current = queue.start_next().unwrap();
        assert_eq!(current.job, "current");
        assert!(!current.stop.load(Ordering::Relaxed));
        assert!(queue.start_next().is_none());
        queue.complete(&current.job, Ok(json!({"ready":true,"total":1})));
        assert_eq!(
            queue.reply(queue.tracked("current").unwrap()).unwrap()["total"],
            1
        );
    }
    #[test]
    fn cancellation_during_a_generation_check_cannot_return_the_next_page() {
        let browser = Browser::new(PathBuf::new());
        let mut query = query("geoip");
        query.track = true;
        query.cidr = "192.0.2.0/24".into();
        for job in ["old", "next"] {
            browser.queue.0.lock().unwrap().pages.push_back(Page {
                job: job.into(),
                stamp: stamp(Path::new(""), &query, 0).unwrap(),
                query: query.clone(),
                phase: Phase::Complete(Ok(json!({"id":job}))),
            });
        }
        let result = browser.read("old", |_| {
            browser.queue.0.try_lock().unwrap().retire(0);
            0
        });
        assert_eq!(result.unwrap_err().code, "RESOURCE_BROWSE_EXPIRED");
        assert_eq!(browser.read("next", |_| 0).unwrap()["id"], "next");
    }

    fn index(kind: &str) -> Index {
        let data = dataset(kind);
        let root = std::env::temp_dir().join(format!(
            "wayrill-geo-{}-{}-{}",
            std::process::id(),
            kind,
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(format!("{kind}.dat")), data).unwrap();
        let q = query(kind);
        let result = Index::load(
            &root,
            &q,
            stamp(&root, &q, 0).unwrap(),
            &AtomicBool::new(false),
        )
        .unwrap();
        fs::remove_file(root.join(format!("{kind}.dat"))).unwrap();
        fs::remove_dir(root).unwrap();
        result
    }
    #[test]
    fn lists_groups_and_exact_domain_types_attributes_and_pages() {
        let mut i = index("geosite");
        let mut q = query("geosite");
        let stop = AtomicBool::new(false);
        assert_eq!(
            i.page(&q, &stop).unwrap()["rows"][0],
            json!({"code":"test","count":4})
        );
        q.group = "test".into();
        q.limit = 2;
        q.offset = 1;
        let page = i.page(&q, &stop).unwrap();
        assert_eq!(page["total"], 4);
        assert_eq!(page["rows"][0]["value"], "regexp:.*\\.test$");
        assert_eq!(page["group"]["attributes"], json!(["CN", "ads", "cn"]));
        q.offset = 3;
        let last = i.page(&q, &stop).unwrap();
        assert_eq!(last["total"], 4);
        assert_eq!(last["rows"].as_array().unwrap().len(), 1);
        assert_eq!(last["rows"][0]["value"], "full:host.test");
        q.query = "test".into();
        q.offset = 1;
        let filtered = i.page(&q, &stop).unwrap();
        assert_eq!(filtered["total"], 3);
        assert_eq!(filtered["rows"][0]["value"], "domain:example.test");
        q.query.clear();
        q.offset = 0;
        q.attributes = vec!["CN".into(), "ads".into()];
        let page = i.page(&q, &stop).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["rows"][0]["value"], "domain:example.test");
        q.query = "EXAMPLE".into();
        assert_eq!(i.page(&q, &stop).unwrap()["total"], 1);
        q.attributes = vec!["missing".into()];
        assert_eq!(i.page(&q, &stop).unwrap()["total"], 0);
        q.attributes = vec!["!cn".into()];
        assert_eq!(i.page(&q, &stop).unwrap()["total"], 0);
    }
    #[test]
    fn shows_ipv4_ipv6_and_reversed_ranges_without_mutating_data() {
        let mut i = index("geoip");
        let mut q = query("geoip");
        q.group = "test".into();
        let stop = AtomicBool::new(false);
        let page = i.page(&q, &stop).unwrap();
        assert_eq!(page["rows"][0]["value"], "1.2.3.0/24");
        assert_eq!(page["rows"][1]["value"], "::1/128");
        let bytes = i.data.clone();
        q.inverse = true;
        assert_eq!(i.page(&q, &stop).unwrap()["rows"][0]["value"], "0.0.0.0/8");
        assert_eq!(i.page(&q, &stop).unwrap()["total"], 152);
        assert_eq!(bytes, i.data);
    }
    #[test]
    fn geoip_pages_survive_search_and_inverse_but_not_file_replacement() {
        let root = std::env::temp_dir().join(format!("wayrill-ip-cache-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut q = query("geoip");
        q.group = "TeSt".into();
        let path = root.join(&q.file);
        let data = dataset("geoip");
        fs::write(&path, &data).unwrap();
        let old = stamp(&root, &q, 0).unwrap();
        let mut index = None;
        let stop = AtomicBool::new(false);
        let first = load_page(&root, &q, &old, &mut index, &stop).unwrap();
        q.limit = 1;
        for offset in [0, 1, 0] {
            q.offset = offset;
            let page = load_page(&root, &q, &old, &mut index, &stop).unwrap();
            assert_eq!(page["rows"][0], first["rows"][offset]);
            assert_eq!(page["total"], 2);
        }
        q.inverse = true;
        let inverse = load_page(&root, &q, &old, &mut index, &stop).unwrap();
        assert_eq!(inverse["total"], 152);
        q.inverse = false;
        q.query = "::".into();
        let filtered = load_page(&root, &q, &old, &mut index, &stop).unwrap();
        assert_eq!(filtered["rows"][0]["value"], "::1/128");
        assert_eq!(filtered["total"], 1);
        stop.store(true, Ordering::Relaxed);
        assert!(load_page(&root, &q, &old, &mut index, &stop).is_err());
        stop.store(false, Ordering::Relaxed);
        // Same filename and length, new resource generation.
        let mut replacement = data;
        let byte = replacement
            .windows(4)
            .position(|ip| ip == [1, 2, 3, 4])
            .unwrap();
        replacement[byte] = 9;
        fs::write(&path, replacement).unwrap();
        let fresh = stamp(&root, &q, 1).unwrap();
        q.query.clear();
        let updated = load_page(&root, &q, &fresh, &mut index, &stop).unwrap();
        assert_eq!(updated["rows"][0]["value"], "9.2.3.0/24");
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
    #[test]
    fn bounds_input_and_rejects_paths_unknown_groups_and_bad_prefixes() {
        let mut i = index("geoip");
        let mut q = query("geoip");
        q.file = "../geoip.dat".into();
        assert!(q.validate().is_err());
        q = query("geoip");
        q.limit = 101;
        assert!(q.validate().is_err());
        q = query("geoip");
        q.group = "missing".into();
        assert!(i.page(&q, &AtomicBool::new(false)).is_err());
        let mut bad = wire(1, &[1, 2, 3, 4]);
        bad.extend([16, 250, 1]);
        assert!(dat::record(&bad, "geoip", || Ok(())).is_err());
    }
    #[test]
    fn asynchronously_caches_pages_and_invalidates_on_file_generation() {
        let root = std::env::temp_dir().join(format!("wayrill-geo-cache-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("geosite.dat"), dataset("geosite")).unwrap();
        let mut browser = Browser::new(root.clone());
        let q = query("geosite");
        assert_eq!(browser.browse(q.clone(), 0).unwrap()["ready"], false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let page = browser.browse(q.clone(), 0).unwrap();
            if page["ready"] == true {
                assert_eq!(page["total"], 1);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(browser.browse(q, 1).unwrap()["ready"], false);
        browser.shutdown();
        fs::remove_file(root.join("geosite.dat")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn retries_a_resource_read_after_a_temporary_sharing_violation() {
        use std::{
            os::windows::fs::OpenOptionsExt,
            time::{Duration, Instant},
        };
        let root = std::env::temp_dir().join(format!("wayrill-geo-retry-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("geosite.dat");
        fs::write(&path, dataset("geosite")).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let mut browser = Browser::new(root.clone());
        let q = query("geosite");
        assert_eq!(browser.browse(q.clone(), 0).unwrap()["ready"], false);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if browser.browse(q.clone(), 0).is_err() {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        drop(lock);
        // No file, timestamp or resource-generation change: Retry must really retry.
        loop {
            let page = browser.browse(q.clone(), 0).unwrap();
            if page["ready"] == true {
                assert_eq!(page["total"], 1);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        browser.shutdown();
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
