use super::*;

fn budget(limit: f64) -> SpendBudget {
    let costs = HashMap::from([("render".to_string(), 20.0), ("free".to_string(), 0.0)]);
    SpendBudget::new(costs, limit, "credits")
}

#[test]
fn spend_budget_counts_only_what_is_added() {
    let budget = budget(0.0);
    assert_eq!(budget.spent(), 0.0);
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
    assert_eq!(budget.spent(), 0.0);
    budget.add(20.0);
    budget.add(2.5);
    assert_eq!(budget.spent(), 22.5);
}

#[test]
fn spend_budget_without_a_limit_never_refuses() {
    let budget = budget(0.0);
    budget.add(1_000_000.0);
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
}

#[test]
fn spend_budget_allows_a_call_that_reaches_the_limit_exactly() {
    let budget = budget(30.0);
    budget.add(10.0);
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
}

#[test]
fn spend_budget_refuses_a_call_that_would_pass_the_limit() {
    let budget = budget(30.0);
    budget.add(10.5);
    let err = budget.check("srv", "render").unwrap_err();
    assert_eq!(
        err.to_string(),
        ToolError::ExecutionFailed(
            "MCP tool 'render' on server 'srv' refused: it costs 20 credits and 10.5 credits is already spent, which would pass the spend limit of 30 credits".into()
        )
        .to_string()
    );
    assert_eq!(budget.spent(), 10.5);
}

#[test]
fn spend_budget_charges_nothing_for_tools_without_a_cost() {
    let budget = budget(30.0);
    budget.add(30.0);
    assert_eq!(budget.check("srv", "free").unwrap(), 0.0);
    assert_eq!(budget.check("srv", "unlisted").unwrap(), 0.0);
    assert!(budget.check("srv", "render").is_err());
}
