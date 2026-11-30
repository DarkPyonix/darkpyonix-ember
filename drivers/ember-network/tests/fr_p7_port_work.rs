use ember_network::work::{
    self as wire, output, work, ListPorts, ListeningPortEntry, ListeningPortOwner,
    ListeningPortScope, Output, PortList, Work,
};

#[tokio::test]
async fn fr_p7_port_work_round_trips_owner_scope_and_optional_address() {
    let request = Work {
        kind: Some(work::Kind::ListPorts(ListPorts {})),
        ..Default::default()
    };
    let listing = Output {
        kind: Some(output::Kind::PortList(PortList {
            ports: vec![
                ListeningPortEntry {
                    port: 8080,
                    scope: ListeningPortScope::Loopback as i32,
                    process: "listener".into(),
                    owner_kind: ListeningPortOwner::Job as i32,
                    owner_id: "job-1".into(),
                    address: Some("127.0.0.1".into()),
                },
                ListeningPortEntry {
                    port: 8081,
                    scope: ListeningPortScope::Any as i32,
                    process: "shell".into(),
                    owner_kind: ListeningPortOwner::Term as i32,
                    owner_id: "term-1".into(),
                    address: None,
                },
            ],
            supported: true,
        })),
    };

    let mut bytes = Vec::new();
    wire::write_frame(&mut bytes, &request).await.unwrap();
    wire::write_frame(&mut bytes, &listing).await.unwrap();
    let mut input = bytes.as_slice();
    assert_eq!(wire::read_frame(&mut input).await.unwrap(), Some(request));
    assert_eq!(wire::read_frame(&mut input).await.unwrap(), Some(listing));
}
