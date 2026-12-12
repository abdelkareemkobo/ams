use ams::{catalog::Catalog, model::Format};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path, process::Command};

fn cli(db: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_ams"))
        .arg("--db")
        .arg(db)
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn write_session(path: &Path, id: &str, project: &str, stamp: &str) {
    let header = json!({"type":"session","id":id,"cwd":project,"timestamp":"2024-01-01T00:00:00Z"});
    let question = json!({"type":"message","timestamp":stamp,"message":{"role":"user","content":"benchmark العربية"}});
    fs::write(path, format!("{header}\n{question}\n")).unwrap();
}

#[test]
fn last_activity_filters_before_limit_and_groups_mirrors_without_losing_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let database = root.join("catalog.db");
    let early = "2026-12-08T00:00:00+02:00";
    let late = "2026-12-08T23:00:00Z";
    for (name, id, project, time) in [
        ("one", "abc", "/work/gpuvec/api", early),
        ("mirror", "abc", "/work/gpuvec/api", early),
        ("other", "other", "/work/gpuvec-other", early),
        ("newer", "newer", "/work/gpuvec/api", late),
        (
            "stale",
            "stale",
            "/work/gpuvec/api",
            "2026-12-07T21:59:59.999Z",
        ),
    ] {
        write_session(&root.join(format!("{name}.jsonl")), id, project, time);
    }
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(root.join("one.jsonl"))
            .unwrap(),
        "{}",
        json!({"type":"message","message":{"role":"assistant","content":"measured with Unicode"}})
    )
    .unwrap();
    let mut db = Catalog::open(&database).unwrap();
    db.scan(&[(Format::Pi, root.to_owned())], 1).unwrap();
    drop(db);
    let args = [
        "--since",
        "2026-12-07T22:00:00Z",
        "--until",
        late,
        "--project",
        "gpuvec",
    ];
    let results = cli(&database, &[&["ls"][..], &args].concat());
    assert_eq!(results.as_array().unwrap().len(), 2);
    let hits = cli(
        &database,
        &[&["find", "benchmark", "-n", "1"][..], &args].concat(),
    );
    assert_eq!(hits[0]["native_id"], "abc");
    let view = cli(&database, &[&["activity", "--compact"][..], &args].concat());
    let sessions = view["projects"]["/work/gpuvec/api"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["resumed"], true);
    assert_eq!(sessions[0]["mirrors"].as_array().unwrap().len(), 1);
    let id = sessions[0]["id"].as_str().unwrap();
    assert_eq!(
        cli(&database, &["show", id, "--last", "1"])[0]["text"],
        "measured with Unicode"
    );
    let users = cli(&database, &["show", id, "--role", "user"]);
    assert_eq!(users.as_array().unwrap().len(), 1);
    assert_eq!(users[0]["text"], "benchmark العربية");
    assert_eq!(
        cli(
            &database,
            &["ls", "--project", "/work/gpuvec/api", "--since", late]
        )[0]["native_id"],
        "newer"
    );
}

#[test]
fn shared_workspace_matches_title_phrase_but_not_body_or_similar_names() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("db");
    for (name, title) in [("right", "GPUvec project overview"), ("wrong", "mygpuvec")] {
        let path = dir.path().join(format!("{name}.jsonl"));
        write_session(&path, name, "/work", "2026-12-10T13:00:00Z");
        writeln!(
            fs::OpenOptions::new().append(true).open(path).unwrap(),
            "{}",
            json!({"type":"title","title":title})
        )
        .unwrap();
    }
    Catalog::open(&database)
        .unwrap()
        .scan(&[(Format::Omp, dir.path().to_owned())], 1)
        .unwrap();
    let matches = cli(&database, &["find", "benchmark", "--project", "gpuvec"]);
    assert_eq!(matches.as_array().unwrap().len(), 1);
    assert_eq!(matches[0]["native_id"], "right");
    for name in ["/work/gpuvec", "benchmark", "gpuvec\" OR \"mygpuvec"] {
        assert_eq!(cli(&database, &["ls", "--project", name]), json!([]));
    }
}

#[test]
fn changes_survive_reopen_append_edit_and_removal_without_reusing_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("test.jsonl");
    let database = dir.path().join("db");
    write_session(&source, "a", "/work", "2025-01-01T00:00:00Z");
    let mut db = Catalog::open(&database).unwrap();
    db.scan(&[(Format::Omp, dir.path().to_owned())], 1).unwrap();
    let cursor = db.cursor().unwrap();
    drop(db);
    let mut file = fs::OpenOptions::new().append(true).open(&source).unwrap();
    for (role, text) in [
        ("assistant", "مرحبا"),
        ("toolResult", "ignored"),
        ("user", "next"),
        ("assistant", "done"),
    ] {
        writeln!(
            file,
            "{}",
            json!({"type":"message","message":{"role":role,"content":text}})
        )
        .unwrap();
    }
    let mut db = Catalog::open(&database).unwrap();
    db.scan(&[], 1).unwrap();
    let page = cli(
        &database,
        &["changes", "--after", &cursor.to_string(), "-n", "2"],
    );
    assert_eq!(page["messages"][0]["text"], "مرحبا");
    assert_eq!(page["messages"][1]["text"], "next");
    assert_eq!(page["has_more"], true);
    let tail = db
        .changes(page["next_cursor"].as_i64().unwrap(), 2)
        .unwrap();
    assert_eq!(tail.messages.len(), 1);
    assert_eq!(tail.messages[0].text, "done");
    assert!(!tail.has_more);
    let id = &tail.messages[0].id;
    let question = db.messages(id, Some("user"), 1).unwrap();
    assert_eq!(question[0].text, "next");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(&source, original.replace("done", "edit")).unwrap();
    db.scan(&[], 1).unwrap();
    let edit = db.changes(tail.next_cursor, 1).unwrap();
    assert_eq!(edit.messages[0].text, "edit");
    db.scan(&[], 1).unwrap();
    assert!(db.changes(edit.next_cursor, 1).unwrap().messages.is_empty());
    db.remove_root(Format::Omp, dir.path()).unwrap();
    assert!(db.changes(0, 10).unwrap().messages.is_empty());
    db.scan(&[(Format::Omp, dir.path().to_owned())], 1).unwrap();
    assert_eq!(
        db.changes(edit.next_cursor, 1).unwrap().messages[0].text,
        "benchmark العربية"
    );
}

#[test]
fn agents_and_codex_mirrors_do_not_double_count_parent_messages() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("child.jsonl");
    let lines = [
        json!({"type":"session_meta","payload":{"id":"child","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"duplicate"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"canonical"},{"type":"reasoning","text":"hidden"}]}}),
    ];
    fs::write(
        &file,
        lines.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    let mut db = Catalog::open(&temp.path().join("db")).unwrap();
    db.scan(&[(Format::Codex, file)], 1).unwrap();
    let child = db.resolve("child").unwrap();
    assert_eq!(child.parent_id.as_deref(), Some("parent"));
    assert!(child.is_subagent);
    let messages = db.changes(0, 5).unwrap().messages;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "canonical");
}
