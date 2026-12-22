use super::*;

#[tokio::test]
async fn only_a_prior_public_delivery_by_the_reviewed_role_closes_its_evidence() {
    use polaris_core::ChatKind;
    let (_workspace,service,task)=setup().await;
    let subject=AgentId::new();
    let other=AgentId::new();
    let store=&service.store;
    let before=store.role_message(task,subject,vec![],ChatKind::Tool,"previous work".into(),None).await.unwrap();
    store.role_message(task,subject,vec![],ChatKind::Reply,"progress".into(),None).await.unwrap();
    store.role_message(task,other,vec![],ChatKind::Delivery,"another role finished".into(),None).await.unwrap();
    let directed=store.role_message(task,subject,vec![other],ChatKind::Delivery,"private audience".into(),None).await.unwrap();
    assert!(store.accepted_delivery_before(task,subject,directed.seq).await.unwrap().is_none());
    let delivery=store.role_message(task,subject,vec![],ChatKind::Delivery,"accepted result".into(),None).await.unwrap();
    let after=store.role_message(task,subject,vec![],ChatKind::Tool,"current work".into(),None).await.unwrap();
    assert!(store.accepted_delivery_before(task,subject,before.seq).await.unwrap().is_none());
    let boundary=store.accepted_delivery_before(task,subject,after.seq).await.unwrap().unwrap();
    assert_eq!(boundary.id,delivery.id);
    assert_eq!(store.recent_tool_output(task,subject,boundary.seq).await.unwrap(),vec!["current work"]);
}

