//! A plan tree flattened into the rows the Plan view draws.

use dbsql::plan::Plan;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanLine {
    /// Depth: 0 for a root.
    pub indent: u32,
    pub label: String,
    /// The server's other facts for this step, on one line.
    pub detail: String,
    /// `rows ~1,200 · cost 35.5 (self 4)`; empty where the server said none of it.
    pub figures: String,
}

/// Pre-order: a step, then the steps that feed it.
pub fn flatten(plans: &[Plan]) -> Vec<PlanLine> {
    fn walk(plan: &Plan, depth: u32, out: &mut Vec<PlanLine>) {
        out.push(PlanLine {
            indent: depth,
            label: plan.label.clone(),
            detail: plan.detail.join(" · "),
            figures: figures(plan),
        });
        for child in &plan.children {
            walk(child, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    for plan in plans {
        walk(plan, 0, &mut out);
    }
    out
}

fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        // Thousands separators, written by hand: no locale lookup for one number.
        let digits = format!("{}", n.abs() as u64);
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        if n < 0.0 { format!("-{out}") } else { out }
    } else {
        format!("{n:.2}")
    }
}

fn figures(plan: &Plan) -> String {
    let mut parts = Vec::new();
    if let Some(rows) = plan.rows {
        parts.push(format!("rows ~{}", number(rows)));
    }
    if let Some(cost) = plan.cost {
        match plan.self_cost {
            Some(own) => parts.push(format!("cost {} (self {})", number(cost), number(own))),
            None => parts.push(format!("cost {}", number(cost))),
        }
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(label: &str, children: Vec<Plan>) -> Plan {
        Plan {
            label: label.into(),
            detail: vec!["Filter: (a > 1)".into(), "Index: i".into()],
            rows: Some(1200.0),
            cost: Some(35.5),
            self_cost: Some(4.0),
            children,
        }
    }

    #[test]
    fn a_tree_is_flattened_in_order_with_depths() {
        let tree = [
            plan(
                "Merge Join",
                vec![plan("Sort", vec![plan("Seq Scan", vec![])])],
            ),
            plan("Second root", vec![]),
        ];
        let flat = flatten(&tree);
        let got: Vec<_> = flat.iter().map(|l| (l.indent, l.label.as_str())).collect();
        assert_eq!(
            got,
            [
                (0, "Merge Join"),
                (1, "Sort"),
                (2, "Seq Scan"),
                (0, "Second root")
            ]
        );
        assert_eq!(flat[0].detail, "Filter: (a > 1) · Index: i");
        assert_eq!(flat[0].figures, "rows ~1,200 · cost 35.50 (self 4)");
    }

    #[test]
    fn a_step_without_figures_has_none() {
        let bare = Plan {
            label: "SCAN t".into(),
            detail: vec![],
            rows: None,
            cost: None,
            self_cost: None,
            children: vec![],
        };
        let flat = flatten(&[bare]);
        assert_eq!(flat[0].figures, "");
        assert_eq!(flat[0].detail, "");
    }
}
