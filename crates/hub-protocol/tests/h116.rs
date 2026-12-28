use hub_protocol::{
    Failure, GetTask, Method, Reply, Request,
    g06::{OpinionPreview, OpinionStart},
};
type Test = Result<(), Box<dyn std::error::Error>>;
fn pair<M: Method>(lines: &mut std::str::Lines<'_>) -> Test {
    let q: Request<M> = serde_json::from_str(lines.next().ok_or("missing request")?)?;
    let r: Reply<M::Output> = serde_json::from_str(lines.next().ok_or("missing reply")?)?;
    assert_eq!(q.method, M::NAME);
    assert_eq!(q.id, r.id);
    assert_eq!(q.params.check(&r.result), Ok(()));
    Ok(())
}
#[test]
fn paired_extensions_and_legacy_card() -> Test {
    let mut lines = include_str!("../../../protocol/ferron/h116/examples.jsonl").lines();
    pair::<OpinionPreview>(&mut lines)?;
    pair::<OpinionStart>(&mut lines)?;
    pair::<GetTask>(&mut lines)?;
    pair::<GetTask>(&mut lines)?;
    let q: Request<OpinionPreview> = serde_json::from_str(lines.next().ok_or("missing request")?)?;
    let failure: Failure = serde_json::from_str(lines.next().ok_or("missing failure")?)?;
    assert_eq!(q.id, failure.id);
    pair::<GetTask>(&mut lines)?;
    assert!(lines.next().is_none());
    Ok(())
}

#[test]
fn effort_required_but_nullable() -> Test {
    let index: serde_json::Value =
        serde_json::from_str(include_str!("../../../protocol/ferron/h116/schemas.json"))?;
    for pointer in [
        "/extensions/context.effective",
        "/methods/opinion.preview/response/$defs/Execution/properties/effective",
    ] {
        let policy = index.pointer(pointer).ok_or("missing policy")?;
        assert!(
            policy
                .get("required")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|fields| fields.iter().any(|key| key == "effort"))
        );
        assert!(
            policy
                .pointer("/properties/effort/type")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|types| types.iter().any(|ty| ty == "null"))
        );
    }
    Ok(())
}
