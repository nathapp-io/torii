//! `torii project`, and what it shows of the keys, through the built binary.

use serde_json::{Value, json};
use torii::store::DEFAULT_PROJECT;

use super::common::TestGateway;
use super::support::*;

/// The words of a command that must succeed, and what it printed.
async fn run(gateway: &TestGateway, line: &str) -> Ran {
    let args: Vec<&str> = line.split_whitespace().collect();
    ok(gateway, &args).await
}

/// The same for a command that says nothing.
async fn quietly(gateway: &TestGateway, line: &str) {
    let ran = run(gateway, line).await;
    assert_eq!((ran.stdout, ran.stderr), (String::new(), String::new()));
}

/// The message of a command that the gateway or the CLI refuses.
async fn refused(gateway: &TestGateway, args: &[&str]) -> String {
    let ran = run_in(gateway.home.path(), args, b"").await;
    assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
    assert_eq!(ran.stdout, "", "{args:?}");
    ran.stderr
}

/// The row of a listing that has `word` as one of its cells.
async fn listed(gateway: &TestGateway, command: &str, word: &str) -> Vec<String> {
    row(&run(gateway, command).await.stdout, word)
}

/// The key a command printed: the one line of its stdout.
fn printed_key(ran: &Ran) -> String {
    let key = ran.stdout.strip_suffix('\n').unwrap();
    assert!(key.starts_with("torii_") && !key.contains(char::is_whitespace));
    key.to_string()
}

#[tokio::test]
async fn the_whole_life_of_a_project_and_its_keys() {
    let (_upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    gateway.account("other", "one", "sk-marker").await;
    let at_first = run(&gateway, "project list").await;
    let header: Vec<_> = at_first
        .stdout
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    let expected = [
        "ID",
        "NAME",
        "ENABLED",
        "KEYS",
        "PROVIDERS",
        "LIMITS",
        "UNCOUNTED",
        "PARALLEL",
    ];
    assert_eq!(header, expected);
    let default = ["1", "default", "yes", "0", "all", "-", "allow", "-"];
    assert_eq!(row(&at_first.stdout, "default"), default);

    let create = "project create app --providers prov --limit day:requests=3";
    let made = run(&gateway, create).await;
    assert_eq!(made.stdout, "");
    assert_eq!(made.stderr, "created project 2\n");
    let one = printed_key(&run(&gateway, "key create one --project app").await);
    let two = printed_key(&run(&gateway, "key create two --project app").await);
    let app = [
        "2",
        "app",
        "yes",
        "2",
        "prov",
        "day:requests=3",
        "allow",
        "-",
    ];
    assert_eq!(listed(&gateway, "project list", "app").await, app);
    let first = ["1", "one", "yes", "all", "-", "app", "allow", "-", "-", "-"];
    assert_eq!(listed(&gateway, "key list", "one").await, first);

    // The two keys use up one limit, and may use the project's providers only.
    assert_eq!(proxy(&gateway, &one, "other").await, 403);
    for key in [&one, &two, &one] {
        assert_eq!(proxy(&gateway, key, "prov").await, 200);
    }
    assert_eq!(proxy(&gateway, &two, "prov").await, 429);

    quietly(&gateway, "project edit app --name web --all-providers").await;
    quietly(&gateway, "project limit web").await;
    let web = ["2", "web", "yes", "2", "all", "-", "allow", "-"];
    assert_eq!(listed(&gateway, "project list", "web").await, web);
    assert_eq!(proxy(&gateway, &one, "other").await, 200);

    run(&gateway, "project create b").await;
    let edit = "key edit 1 --label uno --project b --providers prov";
    quietly(&gateway, edit).await;
    let mut now = listed(&gateway, "key list", "uno").await;
    // It was used above.
    assert_eq!(now.pop().unwrap(), "2027-01-15T08:00:00Z");
    assert_eq!(
        now,
        ["1", "uno", "yes", "prov", "-", "b", "allow", "-", "-"]
    );
    assert_eq!(listed(&gateway, "project list", "web").await[3], "1");
    assert_eq!(listed(&gateway, "project list", "b").await[3], "1");
    assert_eq!(proxy(&gateway, &one, "other").await, 403);
    quietly(&gateway, "key edit 1 --all-providers").await;
    assert_eq!(listed(&gateway, "key list", "uno").await[3], "all");

    let anew = printed_key(&run(&gateway, "key replace 2").await);
    assert_eq!(proxy(&gateway, &two, "prov").await, 401);
    assert_eq!(proxy(&gateway, &anew, "prov").await, 200);

    quietly(&gateway, "project disable web").await;
    assert_eq!(listed(&gateway, "project list", "web").await[2], "no");
    assert_eq!(proxy(&gateway, &anew, "prov").await, 401);
    quietly(&gateway, "project enable web").await;
    assert_eq!(proxy(&gateway, &anew, "prov").await, 200);

    quietly(&gateway, "key delete 2").await;
    assert_eq!(proxy(&gateway, &anew, "prov").await, 401);
    let keys = run(&gateway, "key list").await.stdout;
    assert!(!keys.contains("two"), "{keys}");
    assert_eq!(listed(&gateway, "project list", "web").await[3], "0");
    quietly(&gateway, "project delete web").await;
    let projects = run(&gateway, "project list").await.stdout;
    assert!(!projects.contains("web"), "{projects}");
}

#[tokio::test]
async fn delete_says_what_it_does() {
    let (_upstream, gateway) = setup().await;
    run(&gateway, "project create p").await;
    run(&gateway, "key create k --project p").await;

    let cases = [
        (
            "project delete p",
            "the project still has keys; move or delete them first",
        ),
        (
            "project delete default",
            "the default project cannot be renamed or deleted",
        ),
        (
            "project edit default --name other",
            "the default project cannot be renamed or deleted",
        ),
        ("project delete none", "no such project"),
        ("project enable none", "no such project"),
        ("project limit none", "no such project"),
        ("key create a --project none", "no such project"),
        ("key edit 1 --project none", "no such project"),
        ("key delete 99", "no such key"),
        ("key replace 99", "no such key"),
        ("key edit 99 --label x", "no such key"),
        (
            "project create p",
            "a project with that name already exists",
        ),
    ];
    for (line, message) in cases {
        let args: Vec<&str> = line.split_whitespace().collect();
        let said = refused(&gateway, &args).await;
        assert_eq!(said, format!("torii: {message}\n"), "{line}");
    }

    quietly(&gateway, "key delete 1").await;
    quietly(&gateway, "project delete p").await;
    let names = gateway.store.project_listing().await.unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].name, DEFAULT_PROJECT);
}

#[tokio::test]
async fn usage_by_project() {
    let (upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    run(&gateway, "project create app").await;
    run(&gateway, "project create idle").await;
    let a = printed_key(&run(&gateway, "key create a --project app").await);
    let b = printed_key(&run(&gateway, "key create b --project app").await);
    let c = printed_key(&run(&gateway, "key create c").await);
    for key in [&a, &a, &b, &c] {
        answer(&upstream, 200, WITH_USAGE);
        assert_eq!(proxy(&gateway, key, "prov").await, 200);
    }

    let usage = run(&gateway, "usage --by project").await.stdout;
    assert!(usage.starts_with("PROJECT "), "{usage}");
    let app = ["app", "3", "30", "30.0000", "0"];
    assert_eq!(row(&usage, "app"), app);
    let default = ["default", "1", "10", "10.0000", "0"];
    assert_eq!(row(&usage, "default"), default);
    assert!(!usage.contains("idle"), "{usage}");

    quietly(&gateway, "key delete 2").await;
    assert_eq!(listed(&gateway, "usage --by project", "app").await, app);
    quietly(&gateway, "key delete 1").await;
    quietly(&gateway, "project delete app").await;
    let gone = ["app#2", "(deleted)", "3", "30", "30.0000", "0"];
    assert_eq!(listed(&gateway, "usage --by project", "app#2").await, gone);
}

#[tokio::test]
async fn bad_names_and_unknown_providers_are_refused() {
    let (_upstream, gateway) = setup().await;
    run(&gateway, "project create p --providers prov").await;
    run(&gateway, "key create k --project p").await;
    let long = "a".repeat(65);
    let rule = "`name` must be 1 to 64 characters of a-z 0-9 . _ -, the first a letter or digit";

    for name in ["", ".a", "_a", "A", "a b", "a#1", "a/b", &long] {
        for args in [
            &["project", "create", name][..],
            &["project", "edit", "p", "--name", name],
            // Names that would go into a path.
            &["project", "edit", name, "--all-providers"],
            &["project", "limit", name],
            &["project", "enable", name],
            &["project", "disable", name],
            &["project", "delete", name],
        ] {
            let said = refused(&gateway, args).await;
            assert_eq!(said, format!("torii: {rule}\n"), "{args:?}");
        }
    }
    let body = json!({"name": "-a"}).to_string();
    let (status, reply) = admin(&gateway, "POST", "/projects", &body).await;
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!((status, reply["error"].as_str()), (400, Some(rule)));
    for name in ["7", "a.b_c-1", &long[..64]] {
        run(&gateway, &format!("project create {name}")).await;
    }

    let said = refused(&gateway, &["key", "edit", "1", "--label", "k#2"]).await;
    assert!(said.contains("`label`"), "{said}");
    let said = refused(&gateway, &["key", "create", "A"]).await;
    assert!(said.contains("`label`"), "{said}");

    let unknown = "torii: `providers` names a provider that is not configured\n";
    for line in [
        "project create q --providers nope",
        "project edit p --providers prov,nope",
        "key edit 1 --providers nope",
        "key create j --project p --providers nope",
    ] {
        let args: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(refused(&gateway, &args).await, unknown, "{line}");
    }
    let outside = "torii: provider `other` is not allowed in that project\n";
    for line in [
        "key create j --project p --providers other",
        "key edit 1 --providers other",
    ] {
        let args: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(refused(&gateway, &args).await, outside, "{line}");
    }

    let keys = gateway.store.list_keys().await.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!((keys[0].label.as_str(), &keys[0].providers), ("k", &None));
    let projects = gateway.store.project_listing().await.unwrap();
    assert_eq!(projects.len(), 5);
    let p = projects.iter().find(|project| project.name == "p").unwrap();
    let providers = p.providers.as_ref().unwrap().as_deref();
    assert_eq!(providers, Some(&["prov".to_string()][..]));
}

#[tokio::test]
async fn a_list_that_cannot_be_read_is_shown_and_can_be_set_anew() {
    let (_upstream, gateway) = setup().await;
    run(&gateway, "project create p").await;
    run(&gateway, "key create k --project p").await;
    for table in ["projects WHERE name = 'p'", "gateway_keys WHERE id = 1"] {
        let (table, which) = table.split_once(' ').unwrap();
        let damage = format!("UPDATE {table} SET providers = 'x', limits = 'x' {which}");
        gateway.db.execute(&damage, &damage).await;
    }

    let project = [
        "2",
        "p",
        "yes",
        "1",
        "unreadable",
        "unreadable",
        "allow",
        "-",
    ];
    assert_eq!(listed(&gateway, "project list", "p").await, project);
    let key = [
        "1",
        "k",
        "yes",
        "unreadable",
        "unreadable",
        "p",
        "allow",
        "-",
        "-",
        "-",
    ];
    assert_eq!(listed(&gateway, "key list", "k").await, key);

    // One list at a time, while the others still cannot be read.
    run(&gateway, "key limit 1 day:requests=5").await;
    run(&gateway, "project limit p day:requests=6").await;
    quietly(&gateway, "project edit p --providers prov").await;
    quietly(&gateway, "key edit 1 --providers prov").await;

    let project = ["2", "p", "yes", "1", "prov", "day:requests=6", "allow", "-"];
    assert_eq!(listed(&gateway, "project list", "p").await, project);
    let key = [
        "1",
        "k",
        "yes",
        "prov",
        "day:requests=5",
        "p",
        "allow",
        "-",
        "-",
        "-",
    ];
    assert_eq!(listed(&gateway, "key list", "k").await, key);
}

#[tokio::test]
async fn project_limits_that_can_under_count_are_warned_about() {
    let (_upstream, gateway) = setup().await;
    let under = "warning: a token or cost limit can under-count when a provider reports \
                 no usage; add a requests limit\n";
    let unpriced = "warning: provider other has no prices configured, so its usage will \
                    not count toward a cost limit, except for replies that say what \
                    was billed\n";

    let made = run(&gateway, "project create a --limit day:cost=1").await;
    assert_eq!(made.stderr, format!("created project 2\n{under}{unpriced}"));
    run(&gateway, "project create b --providers prov").await;
    let set = run(&gateway, "project limit b day:cost=1").await;
    assert_eq!((set.stdout, set.stderr), (String::new(), under.to_string()));
    for bad in ["day:requests=0", "nonsense"] {
        let said = refused(&gateway, &["project", "limit", "b", bad]).await;
        assert!(said.contains("`limits`"), "{said}");
    }
    assert_eq!(listed(&gateway, "project list", "b").await[5], "day:cost=1");
}

#[tokio::test]
async fn a_keys_limits_warn_about_the_providers_it_can_reach() {
    let (_upstream, gateway) = setup().await;
    let unpriced = "provider other has no prices configured";
    let cost = "--limit day:cost=1 --limit day:requests=1";
    run(&gateway, "project create narrow --providers prov").await;
    run(&gateway, "project create wide").await;

    // The project keeps the key from the unpriced provider.
    let made = run(&gateway, &format!("key create a --project narrow {cost}")).await;
    assert!(!made.stderr.contains(unpriced), "{}", made.stderr);
    let set = run(&gateway, "key limit 1 day:cost=2 day:requests=1").await;
    assert_eq!(set.stderr, "");

    // As does a project narrowed after the key was given both.
    let both = "key create b --project wide --providers prov,other";
    let made = run(&gateway, &format!("{both} {cost}")).await;
    assert!(made.stderr.contains(unpriced), "{}", made.stderr);
    quietly(&gateway, "project edit wide --providers prov").await;
    let set = run(&gateway, "key limit 2 day:cost=2 day:requests=1").await;
    assert_eq!(set.stderr, "");

    // And a key's own list, in a project that allows more.
    let own = format!("key create c --providers prov {cost}");
    let made = run(&gateway, &own).await;
    assert!(!made.stderr.contains(unpriced), "{}", made.stderr);
}

/// On SQLite only, where a column takes a value that is not text.
#[tokio::test]
async fn a_field_that_is_not_text_is_shown_and_can_be_set_anew() {
    let (_upstream, gateway) = setup().await;
    if gateway.db.is_postgres() {
        return;
    }
    run(&gateway, "project create p").await;
    run(&gateway, "key create k --project p").await;
    for table in ["projects WHERE name = 'p'", "gateway_keys WHERE id = 1"] {
        let (table, which) = table.split_once(' ').unwrap();
        let damage = format!("UPDATE {table} SET providers = x'00', limits = x'00' {which}");
        gateway.db.execute(&damage, &damage).await;
    }

    let project = [
        "2",
        "p",
        "yes",
        "1",
        "unreadable",
        "unreadable",
        "allow",
        "-",
    ];
    assert_eq!(listed(&gateway, "project list", "p").await, project);
    let key = [
        "1",
        "k",
        "yes",
        "unreadable",
        "unreadable",
        "p",
        "allow",
        "-",
        "-",
        "-",
    ];
    assert_eq!(listed(&gateway, "key list", "k").await, key);

    run(&gateway, "key limit 1 day:requests=5").await;
    run(&gateway, "project limit p day:requests=6").await;
    quietly(&gateway, "project edit p --providers prov").await;
    quietly(&gateway, "key edit 1 --providers prov").await;

    let project = ["2", "p", "yes", "1", "prov", "day:requests=6", "allow", "-"];
    assert_eq!(listed(&gateway, "project list", "p").await, project);
    let key = [
        "1",
        "k",
        "yes",
        "prov",
        "day:requests=5",
        "p",
        "allow",
        "-",
        "-",
        "-",
    ];
    assert_eq!(listed(&gateway, "key list", "k").await, key);
}
