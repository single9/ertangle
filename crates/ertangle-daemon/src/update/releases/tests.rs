use std::cell::Cell;
use std::path::PathBuf;

use super::*;

const DAY: u64 = 24 * HOUR_MS;
const NOW: u64 = 100 * DAY;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn rel(version: &str, age_ms: u64) -> Release {
    Release {
        version: version.into(),
        published_ms: NOW - age_ms,
    }
}

fn tmp_dir() -> PathBuf {
    std::env::temp_dir().join(crate::new_id("releases-test"))
}

#[test]
fn names_the_latest_once_a_newer_version_is_three_days_old() {
    let fresh = [rel("1.2.0", DAY), rel("1.1.0", 2 * DAY)];
    assert_eq!(worth_naming(&v("1.0.0"), &fresh, NOW), None);
    let aged = [rel("1.2.0", HOUR_MS), rel("1.1.0", 3 * DAY)];
    assert_eq!(worth_naming(&v("1.0.0"), &aged, NOW), Some(v("1.2.0")));
    // The old one does not count once it is installed.
    assert_eq!(worth_naming(&v("1.1.0"), &aged, NOW), None);
    assert_eq!(worth_naming(&v("1.2.0"), &aged, NOW), None);
}

#[test]
fn reads_both_release_lists() {
    let github = r#"[
        {"tag_name":"v1.3.0","published_at":"1970-01-02T00:00:00Z","draft":true},
        {"tag_name":"v1.2.0","published_at":"1970-01-02T00:00:00Z","prerelease":true},
        {"tag_name":"v1.2.0-rc.1","published_at":"1970-01-02T00:00:00Z"},
        {"tag_name":"v1.1.0","published_at":"1970-01-02T00:00:00Z","draft":false}]"#;
    let day_two = |version: &str| Release {
        version: version.into(),
        published_ms: DAY,
    };
    assert_eq!(parse_github(github), Some(vec![day_two("1.1.0")]));
    let crates = r#"{"versions":[
        {"num":"1.2.0","created_at":"1970-01-02T00:00:00.5+00:00","yanked":true},
        {"num":"1.1.0","created_at":"1970-01-02T00:00:00.123456+00:00","yanked":false}]}"#;
    assert_eq!(parse_crates_io(crates), Some(vec![day_two("1.1.0")]));
    for bad in ["", "<html>", r#"{"message":"rate limited"}"#] {
        assert_eq!(parse_github(bad), None);
        assert_eq!(parse_crates_io(bad), None);
    }
}

#[test]
fn parses_timestamps() {
    assert_eq!(parse_utc_ms("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_utc_ms("2024-03-01T12:00:00Z"),
        Some(1_709_294_400_000)
    );
    for bad in [
        "",
        "2024-03-01",
        "2024-13-01T00:00:00Z",
        "1969-12-31T23:59:59Z",
    ] {
        assert_eq!(parse_utc_ms(bad), None, "{bad}");
    }
}

#[test]
fn asks_once_a_day_and_evaluates_on_every_call() {
    let dir = tmp_dir();
    let asked = Cell::new(0);
    let run = |current: &str, now| {
        check(&dir, Source::Github, &v(current), now, || {
            asked.set(asked.get() + 1);
            Ok(vec![rel("1.1.0", 2 * DAY)])
        })
    };
    assert_eq!(run("1.0.0", NOW), None);
    // The same list crosses 3 days without another request.
    assert_eq!(run("1.0.0", NOW + DAY - 1), None);
    assert_eq!(asked.get(), 1);
    assert_eq!(run("1.0.0", NOW + DAY), Some(v("1.1.0")));
    assert_eq!(run("1.1.0", NOW + DAY), None);
    assert_eq!(asked.get(), 2);
    // A clock set far back does not stop the checks.
    run("1.0.0", NOW - 30 * DAY);
    assert_eq!(asked.get(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_failed_check_counts_for_the_day_and_shows_nothing() {
    let dir = tmp_dir();
    let fail = check(&dir, Source::CratesIo, &v("1.0.0"), NOW, || {
        Err(anyhow!("offline"))
    });
    assert_eq!(fail, None);
    let again = check(&dir, Source::CratesIo, &v("1.0.0"), NOW + HOUR_MS, || {
        panic!("asked twice in a day")
    });
    assert_eq!(again, None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn another_source_neither_asks_again_nor_borrows_the_list() {
    let dir = tmp_dir();
    let old = vec![rel("9.0.0", 9 * DAY)];
    check(&dir, Source::Github, &v("1.0.0"), NOW, || Ok(old));
    let other = check(&dir, Source::CratesIo, &v("1.0.0"), NOW, || {
        panic!("asked twice in a day")
    });
    assert_eq!(other, None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn simultaneous_callers_claim_one_request() {
    let dir = tmp_dir();
    let claims: Vec<bool> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| claim(&dir, Source::Github, NOW).unwrap().0))
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    assert_eq!(claims.iter().filter(|c| **c).count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_builds_are_never_checked() {
    assert_eq!(Source::of(&Method::Source), None);
    assert_eq!(Source::of(&Method::Script), Some(Source::Github));
    let registry = Method::CargoRegistry { root: "/r".into() };
    assert_eq!(Source::of(&registry), Some(Source::CratesIo));
}
