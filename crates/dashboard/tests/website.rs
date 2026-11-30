#[cfg(test)]
mod website {
    use std::path::PathBuf;

    use amafu_dashboard::website::standalone_router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;

    fn app() -> axum::Router {
        standalone_router(
            PathBuf::from("/home/ubuntu/amafu/target/lab-release"),
            PathBuf::from("/home/ubuntu/amafu/docs"),
        )
    }

    #[tokio::test]
    async fn website_pages_are_served() {
        let app = app();
        for path in ["/website", "/website/images", "/website/docs", "/website/site.css", "/website/site.js"] {
            let response = app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    #[tokio::test]
    async fn releases_api_and_download_routes_are_public() {
        let app = app();
        let releases = app
            .clone()
            .oneshot(Request::get("/api/releases?track=stable&arch=amd64").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(releases.status(), StatusCode::OK);

        let latest = app
            .clone()
            .oneshot(Request::get("/downloads/latest/stable/amd64/image").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(latest.status(), StatusCode::TEMPORARY_REDIRECT);
        assert!(latest.headers().contains_key(header::LOCATION));

        let checksum = app
            .oneshot(Request::get("/downloads/latest/stable/amd64/sha256").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(checksum.status(), StatusCode::OK);
    }
}
