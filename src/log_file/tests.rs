use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::TempDir;

use super::*;

/// Ten bytes with its end.
fn line(n: usize) -> String {
    format!("line {n:04}\n")
}

/// Writes the line and expects nothing on stderr.
fn log(log: &LogFile, line: &str) {
    let mut stderr = Vec::new();
    log.write_line(line.as_bytes(), &mut stderr);
    assert_eq!(String::from_utf8(stderr).unwrap(), "");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_full_file_is_put_aside_and_the_oldest_goes() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    let file = LogFile::new(path.clone(), 30, 2);

    for n in 0..3 {
        log(&file, &line(n));
    }
    assert_eq!(names(dir.path()), ["torii.log"], "it is just full");
    for n in 3..10 {
        log(&file, &line(n));
    }

    assert_eq!(
        names(dir.path()),
        ["torii.log", "torii.log.1", "torii.log.2"]
    );
    assert_eq!(read(&path), line(9));
    let of = |lines: std::ops::Range<usize>| lines.map(line).collect::<String>();
    assert_eq!(read(&dir.path().join("torii.log.1")), of(6..9));
    assert_eq!(read(&dir.path().join("torii.log.2")), of(3..6));
}

#[test]
fn a_file_that_is_there_is_continued_and_counts() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    std::fs::write(&path, line(0) + &line(1)).unwrap();
    let file = LogFile::new(path.clone(), 30, 2);

    log(&file, &line(2));
    assert_eq!(read(&path), line(0) + &line(1) + &line(2));
    log(&file, &line(3));

    assert_eq!(read(&path), line(3));
}

#[test]
fn a_line_longer_than_a_file_is_written_whole() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    let file = LogFile::new(path.clone(), 30, 2);
    let long = "x".repeat(100) + "\n";

    log(&file, &long);
    log(&file, &line(1));

    assert_eq!(read(&path), line(1));
    assert_eq!(read(&dir.path().join("torii.log.1")), long);
}

#[test]
fn the_files_are_for_their_owner_only() {
    let dir = TempDir::new().unwrap();
    let file = LogFile::new(dir.path().join("torii.log"), 10, 2);

    log(&file, &line(0));
    log(&file, &line(1));

    assert_eq!(names(dir.path()).len(), 2);
    for name in names(dir.path()) {
        let mode = std::fs::metadata(dir.path().join(&name)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{name}");
    }
}

/// As `rm` or a tool that rotates by itself does.
#[test]
fn a_file_that_was_taken_away_is_made_anew() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    let file = LogFile::new(path.clone(), 1000, 2);
    log(&file, &line(0));

    std::fs::rename(&path, dir.path().join("elsewhere")).unwrap();
    log(&file, &line(1));

    assert_eq!(read(&path), line(1));
    assert_eq!(read(&dir.path().join("elsewhere")), line(0));
}

#[test]
fn what_cannot_be_written_to_the_file_goes_to_stderr() {
    let dir = TempDir::new().unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    let file = LogFile::new(logs.join("torii.log"), 1000, 2);
    log(&file, &line(0));
    std::fs::remove_dir_all(&logs).unwrap();
    let mut stderr = Vec::new();

    file.write_line(line(1).as_bytes(), &mut stderr);
    file.write_line(line(2).as_bytes(), &mut stderr);

    let said = String::from_utf8(stderr).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 3, "{said}");
    assert!(lines[0].contains("cannot write the log file"), "{said}");
    assert!(
        !said.contains("torii.log"),
        "it repeats the setting: {said}"
    );
    assert_eq!(lines[1..], ["line 0001", "line 0002"]);
    // As soon as it can be, it is again, and a new trouble is said anew.
    std::fs::create_dir(&logs).unwrap();
    log(&file, &line(3));
    assert_eq!(read(&logs.join("torii.log")), line(3));
    std::fs::remove_dir_all(&logs).unwrap();
    let mut stderr = Vec::new();
    file.write_line(line(4).as_bytes(), &mut stderr);
    assert_eq!(String::from_utf8(stderr).unwrap().lines().count(), 2);
}

/// Neither is written to nor moved away.
#[test]
fn what_is_not_a_file_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    std::fs::create_dir(&path).unwrap();
    let file = LogFile::new(path, 5, 2);
    let mut stderr = Vec::new();

    file.write_line(line(1).as_bytes(), &mut stderr);
    file.write_line(line(2).as_bytes(), &mut stderr);

    assert!(String::from_utf8(stderr).unwrap().contains("line 0002"));
    assert_eq!(names(dir.path()), ["torii.log"]);
}

#[test]
fn many_threads_lose_and_cut_no_line() {
    let dir = TempDir::new().unwrap();
    let file = LogFile::new(dir.path().join("torii.log"), 5000, 100);
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let file = &file;
            scope.spawn(move || {
                for n in 0..2000 {
                    log(file, &format!("{thread} {n:04} end\n"));
                }
            });
        }
    });

    let mut lines = Vec::new();
    for name in names(dir.path()) {
        let text = read(&dir.path().join(&name));
        assert!(text.len() <= 5000, "{name}: {}", text.len());
        lines.extend(text.lines().map(str::to_string));
    }
    lines.sort();
    let expected: Vec<String> = (0..8)
        .flat_map(|thread| (0..2000).map(move |n| format!("{thread} {n:04} end")))
        .collect();
    assert_eq!(lines, expected);
}

/// Such as in a folder that torii may not write to.
#[test]
fn a_full_file_that_cannot_be_put_aside_grows_and_that_is_said_once() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    let taken = dir.path().join("torii.log.1");
    std::fs::create_dir_all(taken.join("full")).unwrap();
    let file = LogFile::new(path.clone(), 10, 1);
    let mut stderr = Vec::new();

    for n in 0..3 {
        file.write_line(line(n).as_bytes(), &mut stderr);
    }

    assert_eq!(read(&path), line(0) + &line(1) + &line(2));
    let said = String::from_utf8(stderr).unwrap();
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(
        said.contains("cannot put the full log file aside"),
        "{said}"
    );
    std::fs::remove_dir_all(&taken).unwrap();
    log(&file, &line(3));
    assert_eq!(read(&path), line(3));
}

/// As `: > torii.log` does: what is counted is what is in it.
#[test]
fn a_file_that_was_emptied_is_not_full() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("torii.log");
    let file = LogFile::new(path.clone(), 20, 2);
    log(&file, &line(0));
    log(&file, &line(1));

    std::fs::write(&path, "").unwrap();
    log(&file, &line(2));

    assert_eq!(names(dir.path()), ["torii.log"]);
    assert_eq!(read(&path), line(2));
}
