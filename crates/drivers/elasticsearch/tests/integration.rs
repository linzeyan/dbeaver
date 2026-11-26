//! Against a real server: `make db-up-elastic`, then `make test-elastic`.
//! Seeded through `dbhttp`, not through the driver, so the fixture does not depend on the code
//! under test.

use arrow::array::{Array, AsArray};
use arrow::datatypes::Int64Type;
use dbconn::{Browse, Driver, EditedCell, RowDelete, RowEdits, RowInsert, RowUpdate};
use dbhttp::{Auth, HttpClient};
use driver_elasticsearch::ElasticSource;
use http::Method;
use serde_json::{Value, json};
use std::time::Duration;

const URL: &str = "elasticsearch://127.0.0.1:59200/";

fn http() -> HttpClient {
    HttpClient::new(
        url::Url::parse("http://127.0.0.1:59200/").unwrap(),
        Auth::None,
        Duration::from_secs(60),
    )
    .unwrap()
}

/// `docs` documents `{n, label, when, tags}` in a fresh index, refreshed.
async fn seed(index: &str, docs: usize) {
    let c = http();
    let _ = c.json(Method::DELETE, &format!("/{index}"), None).await;
    c.json(
        Method::PUT,
        &format!("/{index}"),
        Some(&json!({"mappings": {"dynamic": false, "properties": {
            "n": {"type": "long"},
            "label": {"type": "keyword"},
            "when": {"type": "date"},
            "geo": {"type": "geo_point"},
            "owner": {"properties": {"name": {"type": "keyword"}, "active": {"type": "boolean"}}}
        }}})),
    )
    .await
    .expect("could not create the index; run `make db-up-elastic`");
    // _bulk takes NDJSON, which `json` does not send, so documents go one at a time with
    // an id the test chooses.
    for i in 1..=docs {
        c.json(
            Method::PUT,
            &format!("/{index}/_doc/{i:04}"),
            Some(
                &json!({"n": i, "label": format!("row-{i}"), "when": "2024-05-01T12:30:00Z",
                         "geo": {"lat": 1.5, "lon": 2.5},
                         "owner": {"name": "o", "active": i % 2 == 0},
                         "stray": "not in the mapping"}),
            ),
        )
        .await
        .unwrap();
    }
    c.json(Method::POST, &format!("/{index}/_refresh"), None)
        .await
        .unwrap();
}

async fn count(driver: &dyn Driver, statement: &str) -> usize {
    let mut s = driver.query(statement, 100).await.unwrap();
    let mut n = 0;
    while let Some(b) = s.next_batch().await.unwrap() {
        n += b.num_rows();
    }
    n
}

async fn apply(driver: &dyn Driver, statements: Vec<String>) {
    for s in statements {
        let mut r = driver
            .query(&s, 10)
            .await
            .unwrap_or_else(|e| panic!("{s}: {e}"));
        while r.next_batch().await.unwrap().is_some() {}
    }
}

fn cell(column: &str, value: &str) -> EditedCell {
    EditedCell {
        column: column.into(),
        value: Some(value.into()),
    }
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn the_navigator_reads_indices_aliases_and_mappings() {
    seed("dbc_nav", 3).await;
    http()
        .json(
            Method::POST,
            "/_aliases",
            Some(&json!({"actions": [{"add": {"index": "dbc_nav", "alias": "dbc_nav_alias"}}]})),
        )
        .await
        .unwrap();
    let d = ElasticSource::connect(URL).await.unwrap();

    let info = d.server_info().await.unwrap();
    assert_eq!(info.product, "Elasticsearch");
    assert!(!info.version.is_empty());
    assert!(d.databases().await.unwrap().is_none());
    assert_eq!(d.schemas().await.unwrap()[0].name, "indices");

    let relations = d.relations("indices").await.unwrap();
    let table = relations.iter().find(|r| r.name == "dbc_nav").unwrap();
    assert_eq!(table.kind, dbconn::RelationKind::Table);
    assert_eq!(table.estimated_rows, Some(3));
    let alias = relations
        .iter()
        .find(|r| r.name == "dbc_nav_alias")
        .unwrap();
    assert_eq!(alias.kind, dbconn::RelationKind::View);
    assert!(relations.iter().all(|r| !r.name.starts_with('.')));

    let columns = d.columns("indices", "dbc_nav").await.unwrap();
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "_id",
            "geo",
            "label",
            "n",
            "owner.active",
            "owner.name",
            "when"
        ]
    );
    assert!(columns[0].is_primary_key);
    assert_eq!(
        columns.iter().find(|c| c.name == "n").unwrap().data_type,
        "long"
    );
    // an alias has columns too, and an index that is not there has none
    assert_eq!(
        d.columns("indices", "dbc_nav_alias").await.unwrap().len(),
        columns.len()
    );
    assert!(
        d.columns("indices", "dbc_no_such_index")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn a_browse_reads_typed_columns_and_keeps_what_the_mapping_lacks() {
    seed("dbc_browse", 5).await;
    let d = ElasticSource::connect(URL).await.unwrap();
    let statement = d.browse(&Browse {
        schema: "indices",
        relation: "dbc_browse",
        filter: Some("n:>2 AND owner.active:true"),
        order: Some("n:desc"),
        keys: &[],
        limit: None,
        offset: None,
    });
    let mut s = d.query(&statement, 10).await.unwrap();
    let batch = s.next_batch().await.unwrap().unwrap();
    assert_eq!(batch.num_rows(), 1, "{statement}");
    let schema = batch.schema();
    let n = batch
        .column(schema.index_of("n").unwrap())
        .as_primitive::<Int64Type>();
    assert_eq!(n.value(0), 4);
    assert_eq!(batch.column(0).as_string::<i32>().value(0), "0004");
    let extra = batch
        .column(schema.index_of("_source_extra").unwrap())
        .as_string::<i32>();
    assert_eq!(extra.value(0), r#"{"stray":"not in the mapping"}"#);
    let geo = batch
        .column(schema.index_of("geo").unwrap())
        .as_string::<i32>();
    assert_eq!(geo.value(0), r#"{"lat":1.5,"lon":2.5}"#);
    assert!(!batch.column(schema.index_of("when").unwrap()).is_null(0));
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn a_cursor_pages_without_repeating_or_skipping() {
    seed("dbc_pages", 130).await;
    let d = ElasticSource::connect(URL).await.unwrap();
    let statement = d.browse(&Browse {
        schema: "indices",
        relation: "dbc_pages",
        filter: None,
        order: Some("n:asc"),
        keys: &[],
        limit: None,
        offset: None,
    });
    let mut cursor = d.cursor(&statement, 50).await.unwrap();
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    while let Some(b) = cursor.fetch().await.unwrap() {
        sizes.push(b.num_rows());
        let ids = b.column(0).as_string::<i32>();
        seen.extend((0..b.num_rows()).map(|i| ids.value(i).to_string()));
        if seen.len() == 50 {
            // a write between pages must not make a row appear twice or vanish
            http()
                .json(Method::PUT, "/dbc_pages/_doc/9999", Some(&json!({"n": 0})))
                .await
                .unwrap();
            http()
                .json(Method::POST, "/dbc_pages/_refresh", None)
                .await
                .unwrap();
        }
    }
    cursor.close().await.unwrap();
    assert_eq!(sizes, [50, 50, 30]);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 130);
    assert!(
        !seen.contains(&"9999".to_string()),
        "the point in time does not see later writes"
    );
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn sql_and_console_requests_both_answer() {
    seed("dbc_sql", 120).await;
    let d = ElasticSource::connect(URL).await.unwrap();

    // SQL, paged by its own cursor (fetch_size 50 over 120 rows)
    let mut s = d
        .query("SELECT n, label FROM dbc_sql ORDER BY n", 50)
        .await
        .unwrap();
    let mut sizes = Vec::new();
    while let Some(b) = s.next_batch().await.unwrap() {
        sizes.push(b.num_rows());
    }
    assert_eq!(sizes, [50, 50, 20]);

    // an error says where
    let bad = "SELECT n FROM dbc_sql WHERE";
    let err = match d.query(bad, 10).await {
        Err(e) => e,
        Ok(_) => panic!("expected an error"),
    };
    assert!(err.statement_position().is_some(), "{err}");

    // not a search: one `response` row of JSON
    let mut s = d
        .query("GET /_cat/indices/dbc_sql?format=json", 10)
        .await
        .unwrap();
    let b = s.next_batch().await.unwrap().unwrap();
    assert_eq!(b.schema().field(0).name(), "response");
    let parsed: Value = serde_json::from_str(b.column(0).as_string::<i32>().value(0)).unwrap();
    assert_eq!(parsed[0]["index"], "dbc_sql");

    // a search in console form is rows, and honours the user's own size
    assert_eq!(
        count(
            &d,
            "POST /dbc_sql/_search\n{\"size\": 7, \"query\": {\"match_all\": {}}}"
        )
        .await,
        7
    );
    assert_eq!(
        count(
            &d,
            "POST /dbc_sql/_search\n{\"query\": {\"range\": {\"n\": {\"lte\": 3}}}}"
        )
        .await,
        3
    );
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn edits_round_trip_through_write_rows() {
    seed("dbc_edit", 3).await;
    let d = ElasticSource::connect(URL).await.unwrap();

    let edits = RowEdits {
        schema: "indices".into(),
        relation: "dbc_edit".into(),
        updates: vec![RowUpdate {
            key: vec![cell("_id", "0001")],
            set: vec![cell("n", "100"), cell("owner.name", "zed")],
        }],
        inserts: vec![RowInsert {
            set: vec![cell("_id", "new"), cell("n", "7"), cell("label", "added")],
        }],
        deletes: vec![RowDelete {
            key: vec![cell("_id", "0003")],
        }],
    };
    let statements = d.write_rows(&edits).await.unwrap();
    assert_eq!(statements.len(), 3);
    apply(&d, statements).await;

    let mut s = d
        .query("POST /dbc_edit/_search\n{\"sort\": [{\"n\": \"asc\"}]}", 10)
        .await
        .unwrap();
    let b = s.next_batch().await.unwrap().unwrap();
    let schema = b.schema();
    let ids: Vec<String> = (0..b.num_rows())
        .map(|i| b.column(0).as_string::<i32>().value(i).to_string())
        .collect();
    assert_eq!(ids, ["0002", "new", "0001"]);
    let n = b
        .column(schema.index_of("n").unwrap())
        .as_primitive::<Int64Type>();
    assert_eq!(n.value(2), 100);
    let owner = b
        .column(schema.index_of("owner.name").unwrap())
        .as_string::<i32>();
    assert_eq!(owner.value(2), "zed");

    // a chosen _id that exists is refused, not overwritten
    let again = RowEdits {
        schema: "indices".into(),
        relation: "dbc_edit".into(),
        updates: vec![],
        inserts: vec![RowInsert {
            set: vec![cell("_id", "0001"), cell("n", "1")],
        }],
        deletes: vec![],
    };
    let statements = d.write_rows(&again).await.unwrap();
    assert!(d.query(&statements[0], 10).await.is_err());
}

#[tokio::test]
#[ignore = "requires the Elasticsearch container (make db-up-elastic)"]
async fn a_missing_index_and_a_bad_address_fail_with_sentences() {
    let d = ElasticSource::connect(URL).await.unwrap();
    let err = match d.query("POST /dbc_no_such_index/_search\n{}", 10).await {
        Err(e) => e,
        Ok(_) => panic!("expected an error"),
    };
    assert!(err.to_string().contains("404"), "{err}");
    let down = match ElasticSource::connect("elasticsearch://user:secret@127.0.0.1:1/").await {
        Err(e) => e.to_string(),
        Ok(_) => panic!("nothing listens there"),
    };
    assert!(!down.contains("secret"), "{down}");
}
