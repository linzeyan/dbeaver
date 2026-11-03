//! Comparing two schemas, each read through its own connection.

use crate::Connection;
use dbconn::DbResult;
pub use dbdiff::{Difference, Kind, Report, Verdict};

/// What differs between `ls` on `left` and `rs` on `right`.
///
/// Each side is read under its own connection's lane, one after the other and never both at
/// once: the two may be the same connection (two schemas on one server), and holding that lane
/// twice would wait on itself. The lane is released between the reads, so a query running on
/// another tab of the same connection is not starved for the whole comparison.
pub async fn compare(
    left: &Connection,
    ls: &str,
    right: &Connection,
    rs: &str,
) -> DbResult<Report> {
    let this = {
        let _lane = left.lane().await;
        dbdiff::read(left.driver().as_ref(), ls).await?
    };
    let that = {
        let _lane = right.lane().await;
        dbdiff::read(right.driver().as_ref(), rs).await?
    };
    Ok(dbdiff::compare(&this, &that))
}
