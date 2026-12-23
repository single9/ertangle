//! Telling whether a newer release is worth announcing, with at most one request a day.

use std::fs::File;
use std::path::Path;

use anyhow::{anyhow, Context, Result};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use tr::tr;

use super::{fetch_json, method_of, Env, Method, Version, CRATE_URL};

const RELEASES_URL: &str = "https://api.github.com/repos/single9/ertangle/releases?per_page=30";
const CACHE_FILE: &str = "update-check.json";
const LOCK_FILE: &str = "update-check.lock";
const HOUR_MS: u64 = 60 * 60 * 1000;
const CHECK_INTERVAL_MS: u64 = 24 * HOUR_MS;
/// How long a newer version has to be out before it is announced.
const MIN_AGE_MS: u64 = 3 * 24 * HOUR_MS;

/// Where the release list comes from: what the installation method can actually install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Github,
    CratesIo,
}

impl Source {
    fn of(method: &Method) -> Option<Self> {
        match method {
            Method::Script | Method::CargoGit { .. } => Some(Self::Github),
            Method::Binstall { .. } | Method::CargoRegistry { .. } => Some(Self::CratesIo),
            Method::Source => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Release {
    version: String,
    published_ms: u64,
}

/// The last check. It keeps the list rather than the decision, which depends on the time and
/// on the running version.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cache {
    checked_ms: u64,
    source: Source,
    releases: Vec<Release>,
}

/// The newest version to name when some version newer than `current` has been out for 3 days.
fn worth_naming(current: &Version, releases: &[Release], now_ms: u64) -> Option<Version> {
    let newer: Vec<(Version, u64)> = releases
        .iter()
        .filter_map(|r| Some((Version::parse(&r.version)?, r.published_ms)))
        .filter(|(v, _)| v > current)
        .collect();
    let aged = newer
        .iter()
        .any(|(_, at)| now_ms.saturating_sub(*at) >= MIN_AGE_MS);
    aged.then(|| newer.into_iter().map(|(v, _)| v).max())
        .flatten()
}

/// Looks for a new release for the binary at `exe`, asking the network at most once a day.
/// `None` for source builds, and after any failure with nothing cached.
pub fn new_version(exe: &Path, current: &Version) -> Option<Version> {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let source = Source::of(&method_of(&exe))?;
    let dir = crate::state_dir();
    check(&dir, source, current, crate::now_millis(), || {
        fetch_releases(source, &Env::default())
    })
}

fn check(
    dir: &Path,
    source: Source,
    current: &Version,
    now_ms: u64,
    fetch: impl FnOnce() -> Result<Vec<Release>>,
) -> Option<Version> {
    let claimed = claim(dir, source, now_ms);
    let cache = match claimed {
        Ok((true, mut cache)) => {
            match fetch() {
                Ok(releases) => {
                    cache.releases = releases;
                    if let Err(e) = locked(dir, || write_cache(dir, &cache)) {
                        tracing::warn!("saving the release list failed: {e:#}");
                    }
                }
                Err(e) => tracing::warn!("update check failed: {e:#}"),
            }
            cache
        }
        Ok((false, cache)) => cache,
        Err(e) => {
            tracing::warn!("update check skipped: {e:#}");
            return None;
        }
    };
    (cache.source == source)
        .then(|| worth_naming(current, &cache.releases, now_ms))
        .flatten()
}

/// Records a check as done before making it, so that TUIs starting together ask only once.
/// Returns whether this caller is to make the request, and the cache.
fn claim(dir: &Path, source: Source, now_ms: u64) -> Result<(bool, Cache)> {
    locked(dir, || {
        let old: Option<Cache> = std::fs::read(dir.join(CACHE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(cache) = old.as_ref().filter(|c| !is_due(c.checked_ms, now_ms)) {
            return Ok((false, cache.clone()));
        }
        let cache = Cache {
            checked_ms: now_ms,
            source,
            releases: old
                .filter(|c| c.source == source)
                .map_or_else(Vec::new, |c| c.releases),
        };
        write_cache(dir, &cache)?;
        Ok((true, cache))
    })
}

fn is_due(checked_ms: u64, now_ms: u64) -> bool {
    match now_ms.checked_sub(checked_ms) {
        Some(age) => age >= CHECK_INTERVAL_MS,
        // The clock went back. Allow for small corrections, but do not wait until it catches up.
        None => checked_ms - now_ms > HOUR_MS,
    }
}

fn locked<T>(dir: &Path, work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(dir)?;
    let file = File::options()
        .create(true)
        .append(true)
        .open(dir.join(LOCK_FILE))?;
    let _lock =
        Flock::lock(file, FlockArg::LockExclusive).map_err(|(_, e)| anyhow!("flock: {e}"))?;
    work()
}

fn write_cache(dir: &Path, cache: &Cache) -> Result<()> {
    let tmp = dir.join(format!("{CACHE_FILE}.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(cache)?)?;
    std::fs::rename(&tmp, dir.join(CACHE_FILE)).context("rename")
}

/// Reads a reply of one of the sources.
type Parser = fn(&str) -> Option<Vec<Release>>;

fn fetch_releases(source: Source, env: &Env) -> Result<Vec<Release>> {
    let (url, parse): (&str, Parser) = match source {
        Source::Github => (RELEASES_URL, parse_github),
        Source::CratesIo => (CRATE_URL, parse_crates_io),
    };
    parse(&fetch_json(env, url)?).ok_or_else(|| anyhow!(tr!("版本清單的格式無法辨識")))
}

/// A published, stable release entry, or `None`.
fn release(version: Option<&str>, published: Option<&str>) -> Option<Release> {
    let version = Version::parse(version?)?;
    version.pre.is_none().then_some(())?;
    Some(Release {
        version: version.to_string(),
        published_ms: parse_utc_ms(published?)?,
    })
}

fn parse_github(json: &str) -> Option<Vec<Release>> {
    let list: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
    let flag = |r: &serde_json::Value, key| r.get(key).and_then(|v| v.as_bool()) == Some(true);
    let text = |r: &serde_json::Value, key: &str| r.get(key)?.as_str().map(str::to_string);
    Some(
        list.iter()
            .filter(|r| !flag(r, "draft") && !flag(r, "prerelease"))
            .filter_map(|r| {
                release(
                    text(r, "tag_name").as_deref(),
                    text(r, "published_at").as_deref(),
                )
            })
            .collect(),
    )
}

fn parse_crates_io(json: &str) -> Option<Vec<Release>> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let list = value.get("versions")?.as_array()?;
    Some(
        list.iter()
            .filter(|r| r.get("yanked").and_then(|v| v.as_bool()) != Some(true))
            .filter_map(|r| {
                release(
                    r.get("num").and_then(|v| v.as_str()),
                    r.get("created_at").and_then(|v| v.as_str()),
                )
            })
            .collect(),
    )
}

/// Milliseconds since the epoch of a UTC timestamp such as `2026-12-23T08:09:10Z`. Fractions
/// are dropped.
fn parse_utc_ms(text: &str) -> Option<u64> {
    let (date, time) = text.split_once('T')?;
    let numbers = |s: &str, sep| {
        s.split(sep)
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
    };
    let &[year, month, day] = numbers(date, '-')?.as_slice() else {
        return None;
    };
    let end = time.find(['.', 'Z', '+'])?;
    let &[hour, minute, second] = numbers(time.get(..end)?, ':')?.as_slice() else {
        return None;
    };
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from the civil calendar, counting the year from March.
    let y = if month <= 2 { year - 1 } else { year };
    let m = (month + 9) % 12;
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 1;
    let days = days.checked_sub(719_468)?;
    Some((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000)
}

#[cfg(test)]
mod tests;
