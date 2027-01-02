use ember_server::owner::{RouteClass, ROUTES};

const CONTRACT: &str = include_str!("../../../docs/agents.openapi.yaml");

#[test]
fn fr_l20_agent_and_session_openapi_matches_the_route_table() {
    use RouteClass::{Owner, Token};

    let expected = [
        ("GET", "/api/agents/settings", Token),
        ("PUT", "/api/agents/{agent}/settings", Owner),
        ("GET", "/api/agents/profiles", Token),
        ("PUT", "/api/agents/profiles/{id}", Owner),
        ("DELETE", "/api/agents/profiles/{id}", Owner),
        ("GET", "/api/agents/unreachable-proxies", Token),
        ("GET", "/api/agents/models", Token),
        ("POST", "/api/sessions", Token),
        ("GET", "/api/sessions/{id}", Token),
    ];
    let paths = CONTRACT
        .split_once("\npaths:\n")
        .unwrap()
        .1
        .split_once("\ncomponents:\n")
        .unwrap()
        .0;
    let mut path = "";
    let mut operations = Vec::new();
    for line in paths.lines() {
        if line.starts_with("  /") {
            path = line.trim().trim_end_matches(':');
        } else {
            let method = match line {
                "    get:" => "GET",
                "    put:" => "PUT",
                "    delete:" => "DELETE",
                "    post:" => "POST",
                _ => continue,
            };
            operations.push((method, path));
        }
    }

    assert_eq!(operations.len(), expected.len());
    for (method, path, class) in expected {
        assert!(ROUTES.contains(&(method, path, class)), "{method} {path}");
        assert!(operations.contains(&(method, path)), "{method} {path}");
    }
}
