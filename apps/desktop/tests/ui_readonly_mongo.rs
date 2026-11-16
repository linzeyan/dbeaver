//! V5b: a Read-only MongoDB connection refuses insert / update / delete / drop command documents
//! typed in the Query tab; a `find` still runs.
mod ui_common;
use ui_common::*;

fn sh(js: &str) -> String {
    docker_exec("mongo-test", &["mongosh", "--quiet", "--eval", js])
}

#[test]
#[ignore = "needs MongoDB: make db-up-mongo"]
fn read_only_mongo_refuses_writes() {
    sh(
        "const d=db.getSiblingDB('v5ro'); d.items.drop(); d.items.insertMany([{name:'apple', qty:5},{name:'banana', qty:3}])",
    );
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server_read_only(ui, "MongoDB", 57017);

    for write in [
        r#"{"insert": "items", "$db": "v5ro", "documents": [{"name": "fig"}]}"#,
        r#"{"update": "items", "$db": "v5ro", "updates": [{"q": {"name": "apple"}, "u": {"$set": {"qty": 99}}}]}"#,
        r#"{"delete": "items", "$db": "v5ro", "deletes": [{"q": {}, "limit": 0}]}"#,
        r#"{"drop": "items", "$db": "v5ro"}"#,
    ] {
        assert_refused_read_only(ui, write);
        assert_eq!(
            sh(
                "db.getSiblingDB('v5ro').items.find().sort({qty:1}).toArray().map(d=>d.name+':'+d.qty).join(',')"
            ),
            "banana:3,apple:5",
            "a read-only connection ran {write}"
        );
    }

    // A find still runs.
    run_in_query_tab(
        ui,
        r#"{"find": "items", "$db": "v5ro", "sort": {"qty": 1}}"#,
        "Run",
    );
    pump_until_with(&|| format!("find result; labels {:?}", labels(ui)), || {
        find(ui, "name row 2").is_some()
    });
    assert_eq!(column(ui, "name"), ["banana", "apple"]);
}
