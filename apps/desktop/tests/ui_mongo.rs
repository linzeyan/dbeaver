//! V5b: MongoDB through the UI — navigator, Content (ObjectId, nested, array), an edit / add /
//! delete saved as command documents and re-read with mongosh, the Query tab (`find`, an
//! aggregate, a malformed command).
mod ui_common;
use ui_common::*;

fn sh(js: &str) -> String {
    docker_exec("mongo-test", &["mongosh", "--quiet", "--eval", js])
}

fn names() -> String {
    sh(
        "db.getSiblingDB('v5m').items.find().sort({qty:1}).toArray().map(d=>d.name+':'+d.qty).join(',')",
    )
}

#[test]
#[ignore = "needs MongoDB: make db-up-mongo"]
fn mongo_ui_flows() {
    sh(
        "const d=db.getSiblingDB('v5m'); d.items.drop(); d.items.insertMany([\
        {_id: ObjectId('650000000000000000000001'), name:'apple', qty:5, meta:{color:'red'}, tags:['a','b']},\
        {_id: ObjectId('650000000000000000000002'), name:'banana', qty:3, meta:{color:'yellow'}, tags:[]},\
        {_id: ObjectId('650000000000000000000003'), name:'cherry', qty:8, meta:{color:'red'}, tags:['c']}])",
    );
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server(ui, "MongoDB", 57017);

    // Navigator: database, then its collection.
    click(ui, "v5m");
    pump_until_with(&|| format!("items; {:?}", labels(ui)), || {
        find(ui, "items").is_some()
    });
    click(ui, "items");
    click(ui, "Content");
    pump_until_with(&|| format!("rows; {:?}", labels(ui)), || {
        find(ui, "name row 3").is_some()
    });
    wait_rows(ui, 3);
    assert_eq!(
        column(ui, "_id"),
        [
            "650000000000000000000001",
            "650000000000000000000002",
            "650000000000000000000003"
        ]
    );
    assert!(
        labels(ui).iter().any(|l| l == "objectId"),
        "_id is typed as an ObjectId: {:?}",
        labels(ui)
    );
    assert_eq!(column(ui, "name"), ["apple", "banana", "cherry"]);
    assert_eq!(column(ui, "qty"), ["5", "3", "8"]);
    // F1: uniform documents put nothing in `_extra`, and a column of NULLs is not drawn for it.
    assert!(
        find(ui, "_extra").is_none(),
        "no all-NULL _extra column: {:?}",
        labels(ui)
    );
    assert_eq!(cell(ui, 1, "meta").as_deref(), Some("{\"color\":\"red\"}"));
    assert_eq!(cell(ui, 1, "tags").as_deref(), Some("[\"a\",\"b\"]"));

    // Edit a string field: Save names the statement (an `update` command document).
    edit_cell(ui, 1, "name", "apricot");
    assert_eq!(mark(ui, 1, "name"), "edited");
    assert_eq!(
        names(),
        "banana:3,apple:5,cherry:8",
        "nothing written before Save"
    );
    click(ui, "Preview the statements");
    let doc = value(ui, "Statements");
    assert!(
        doc.contains("\"update\"") && doc.contains("apricot"),
        "the preview is an update command document: {doc}"
    );
    click(ui, "Close");
    click(ui, "Save the changes");
    pump_until_with(&|| format!("Saved; labels {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l == "Saved 1 statement")
    });
    assert_eq!(
        names(),
        "banana:3,apricot:5,cherry:8",
        "mongosh re-read after the edit"
    );

    // Add a document and delete one, Save, re-read.
    wait_rows(ui, 3);
    context_item(ui, 3, "name", "Add Row");
    assert_eq!(row_count(ui), 4);
    edit_cell(ui, 4, "name", "fig");
    edit_cell(ui, 4, "qty", "2");
    context_item(ui, 2, "name", "Delete Row");
    assert_eq!(mark(ui, 2, "name"), "deleted");
    click(ui, "Save the changes");
    // Deleting asks first; the dialog's own Save is the last "Save" in the tree.
    pump_until_with(&|| format!("the delete question; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.starts_with("Delete 1 row in"))
    });
    all(ui, "Save")
        .last()
        .unwrap()
        .invoke_accessible_default_action();
    settle();
    pump_until_with(
        &|| format!("the edit bar to go away; labels {:?}", labels(ui)),
        || !can_save_staged(ui),
    );
    assert_eq!(
        names(),
        "fig:2,apricot:5,cherry:8",
        "mongosh re-read after add + delete"
    );

    // Query tab: a find command document, then an aggregate.
    run_in_query_tab(
        ui,
        r#"{"find": "items", "$db": "v5m", "filter": {"qty": {"$gt": 3}}, "sort": {"qty": 1}}"#,
        "Run",
    );
    pump_until_with(&|| format!("find result; {:?}", labels(ui)), || {
        find(ui, "name row 2").is_some()
    });
    assert_eq!(column(ui, "name"), ["apricot", "cherry"]);
    type_into(
        ui,
        "SQL editor",
        r#"{"aggregate": "items", "$db": "v5m", "pipeline": [{"$group": {"_id": "$meta.color", "n": {"$sum": 1}}}, {"$sort": {"_id": 1}}], "cursor": {}}"#,
    );
    click(ui, "Run");
    pump_until_with(&|| format!("aggregate result; {:?}", labels(ui)), || {
        find(ui, "n row 1").is_some()
    });
    assert_eq!(column(ui, "_id"), ["NULL", "red"]); // fig has no meta
    assert_eq!(column(ui, "n"), ["1", "2"]);

    // A malformed command document: the parser's message, no crash.
    type_into(ui, "SQL editor", r#"{"find": "items" oops}"#);
    click(ui, "Run");
    pump_until_with(&|| format!("an error; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.contains("expected"))
    });
    // A well-formed command the server rejects: its own message.
    type_into(ui, "SQL editor", r#"{"nosuchcommand": 1, "$db": "v5m"}"#);
    click(ui, "Run");
    pump_until_with(&|| format!("the server's error; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.contains("nosuchcommand"))
    });
}
