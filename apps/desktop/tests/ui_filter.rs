//! Flow 2: the filter bar — a rule, Custom WHERE, and clearing.
mod ui_common;
use ui_common::*;

#[test]
fn filter_rule_custom_where_and_clear() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);

    // A rule: qty = 3 -> banana and date.
    click(ui, "Add a condition");
    choose(ui, "Filter column", "qty");
    assert_eq!(value(ui, "Filter operator"), "=");
    type_into(ui, "Filter value", "3");
    submit(ui, "Filter value");
    wait_rows(ui, 2);
    assert_eq!(column(ui, "name"), ["banana", "date"]);
    assert!(status(ui).contains("2 rows"), "status: {:?}", status(ui));
    // While a rule exists, Custom shows what it composes.
    assert!(
        value(ui, "Custom WHERE").contains("qty"),
        "custom: {:?}",
        value(ui, "Custom WHERE")
    );

    // Removing the rule edits the bar (the rows stay filtered until it is applied, as with any
    // edit of the bar); applying the now-empty bar restores every row.
    click(ui, "Remove this condition");
    assert!(find(ui, "Filter value").is_none());
    assert_eq!(row_count(ui), 2, "removing a rule alone does not reload");
    submit(ui, "Custom WHERE");
    wait_rows(ui, 5);

    // Custom WHERE, typed as the database's own language.
    type_into(ui, "Custom WHERE", "qty > 4");
    submit(ui, "Custom WHERE");
    wait_rows(ui, 2);
    assert_eq!(column(ui, "name"), ["apple", "cherry"]);

    // Clearing the field and applying restores every row.
    type_into(ui, "Custom WHERE", "");
    submit(ui, "Custom WHERE");
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["apple", "banana", "cherry", "date", "elder"]
    );
}
