//! V5b: Elasticsearch through the UI — navigator, Content, the Query tab (a DSL `_search` and an
//! SQL query, a bad query), and what editing does.
mod ui_common;
use ui_common::*;

fn curl(method: &str, path: &str, body: &str) -> String {
    let mut c = std::process::Command::new("curl");
    c.args(["-s", "-X", method, &format!("http://127.0.0.1:59200{path}")]);
    c.args(["-H", "Content-Type: application/json"]);
    if !body.is_empty() {
        c.args(["-d", body]);
    }
    String::from_utf8_lossy(&c.output().expect("curl").stdout).into_owned()
}

#[test]
#[ignore = "needs Elasticsearch: make db-up-elastic"]
fn elastic_ui_flows() {
    curl("DELETE", "/v5es", "");
    curl(
        "PUT",
        "/v5es",
        r#"{"mappings":{"properties":{"name":{"type":"keyword"},"qty":{"type":"integer"}}}}"#,
    );
    for (id, name, qty) in [(1, "apple", 5), (2, "banana", 3), (3, "cherry", 8)] {
        curl(
            "PUT",
            &format!("/v5es/_doc/{id}?refresh=true"),
            &format!(r#"{{"name":"{name}","qty":{qty}}}"#),
        );
    }
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server(ui, "Elasticsearch", 59200);
    eprintln!("NAV {:?}", labels(ui));
    click(ui, "indices");
    pump_until_with(&|| format!("v5es; {:?}", labels(ui)), || {
        find(ui, "v5es").is_some()
    });
    click(ui, "v5es");
    click(ui, "Content");
    pump_until_with(&|| format!("rows; {:?}", labels(ui)), || {
        find(ui, "name row 3").is_some()
    });
    settle();
    assert_eq!(column(ui, "_id"), ["1", "2", "3"]);
    assert_eq!(column(ui, "name"), ["apple", "banana", "cherry"]);
    assert_eq!(column(ui, "qty"), ["5", "3", "8"]);
    // F1: every field is mapped, so nothing lands in the trailing `_source_extra`, and a column of
    // NULLs is not drawn for it.
    assert!(
        find(ui, "_source_extra").is_none(),
        "no all-NULL _source_extra column: {:?}",
        labels(ui)
    );

    // Editing IS supported: a keyword field is saved as a console-form `_update` request.
    edit_cell(ui, 1, "name", "apricot");
    assert_eq!(mark(ui, 1, "name"), "edited");
    click(ui, "Preview the statements");
    let req = value(ui, "Statements");
    assert!(
        req.starts_with("POST /v5es/_update/1") && req.contains("apricot"),
        "the preview is the update request: {req}"
    );
    click(ui, "Close");
    click(ui, "Save the changes");
    pump_until_with(&|| format!("Saved; labels {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l == "Saved 1 statement")
    });
    assert!(curl("GET", "/v5es/_doc/1", "").contains("\"name\":\"apricot\""));

    // Query tab: a DSL `_search`, then Elasticsearch SQL.
    run_in_query_tab(
        ui,
        "POST /v5es/_search\n{\"query\": {\"range\": {\"qty\": {\"gt\": 3}}}, \"sort\": [{\"qty\": \"asc\"}]}",
        "Run",
    );
    pump_until_with(&|| format!("dsl; {:?}", labels(ui)), || {
        find(ui, "name row 2").is_some()
    });
    assert_eq!(column(ui, "name"), ["apricot", "cherry"]);
    type_into(
        ui,
        "SQL editor",
        "SELECT name, qty FROM v5es WHERE qty > 3 ORDER BY qty",
    );
    click(ui, "Run");
    pump_until_with(&|| format!("sql; {:?}", labels(ui)), || {
        find(ui, "qty row 2").is_some() && find(ui, "_id row 1").is_none()
    });
    assert_eq!(column(ui, "name"), ["apricot", "cherry"]);
    assert_eq!(column(ui, "qty"), ["5", "8"]);

    // A bad query: the server's own reason is on screen (not just a footer saying "error").
    type_into(
        ui,
        "SQL editor",
        "POST /v5es/_search\n{\"query\": {\"nonsense\": {}}}",
    );
    click(ui, "Run");
    pump_until_with(&|| format!("the server's reason; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.contains("unknown query [nonsense]"))
    });
}
