#[cfg(test)]
mod website {
    use std::path::PathBuf;

    use amafu_dashboard::website::standalone_router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;

    fn releases() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let stable = root.path().join("26.12.12");
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(stable.join("node-image.tar"), b"image").unwrap();
        std::fs::write(stable.join("node-image.json"), br#"{"version":"26.12.12"}"#).unwrap();
        std::fs::write(stable.join("amafu-installer.img"), b"stick").unwrap();
        root
    }

    fn app_serving(releases: &std::path::Path) -> axum::Router {
        standalone_router(
            releases.to_path_buf(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs"),
        )
    }

    fn app() -> axum::Router {
        app_serving(std::path::Path::new("/nonexistent"))
    }

    #[tokio::test]
    async fn website_pages_are_served() {
        let app = app();
        for path in ["/", "/images", "/docs", "/site.css", "/site.js"] {
            let response =
                app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    #[tokio::test]
    async fn releases_api_and_download_routes_are_public() {
        let releases = releases();
        let app = app_serving(releases.path());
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

    #[tokio::test]
    async fn a_release_offers_its_installer_and_its_signed_manifest() {
        let releases = releases();
        let app = app_serving(releases.path());
        let installer = app
            .clone()
            .oneshot(Request::get("/downloads/stable/26.12.12/amd64/installer").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(installer.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(installer.headers()[header::LOCATION], "/artifacts/26.12.12/amafu-installer.img");
        let manifest = app
            .oneshot(Request::get("/downloads/stable/26.12.12/amd64/manifest").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = axum::body::to_bytes(manifest.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], br#"{"version":"26.12.12"}"#);
    }
}
