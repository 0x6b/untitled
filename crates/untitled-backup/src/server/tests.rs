use axum::body::Body;
use serde_json::{Value, from_slice};
use tempfile::tempdir;
use tokio::sync::oneshot::channel;
use tower::ServiceExt;

use super::*;

#[tokio::test]
async fn only_the_launching_page_can_start_one_session() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("untitled");
    let (done, result) = channel();
    let router = routes(Arc::new(Local {
        host: "localhost:4321".into(),
        launch: Mutex::new(Some("launch".into())),
        token: "session".into(),
        session: Mutex::new(Session {
            roots: Roots {
                state: root.clone(),
                config: root.clone(),
                data: root,
            },
            legacy: None,
            operation: Operation::new(None)?,
            done: Some(done),
        }),
    }));
    let post = |path: &str, host: &str, origin: &str, token: &str| {
        router.clone().oneshot(
            Request::post(path)
                .header("Host", host)
                .header("Origin", origin)
                .header("X-Untitled-Token", token)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let host = "localhost:4321";
    let origin = "http://localhost:4321";
    for (h, o, token) in [
        ("example.org", origin, "launch"),
        (host, "http://localhost:1234", "launch"),
        (host, origin, "wrong"),
    ] {
        assert_eq!(post("/info", h, o, token).await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    let response = post("/info", host, origin, "launch").await.unwrap();
    assert_eq!(response.headers()["x-untitled-token"], "session");
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let info: Value = from_slice(&body)?;
    assert_eq!(info["mode"], "backup");
    assert_eq!(info["size"], 0);
    assert_eq!(info["app"], APP);
    assert_eq!(info["filekey"], FILEKEY);
    for path in ["/info", "/prepare", "/cancel"] {
        assert_eq!(
            post(path, host, origin, "launch").await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let cancelled = post("/cancel", host, origin, "session").await.unwrap();
    assert_eq!(cancelled.status(), StatusCode::OK);
    assert_eq!(axum::body::to_bytes(cancelled.into_body(), 4).await.unwrap(), "null");
    assert!(result.await.unwrap().is_err());
    assert_eq!(post("/prepare", host, origin, "session").await.unwrap().status(), StatusCode::GONE);
    Ok(())
}
