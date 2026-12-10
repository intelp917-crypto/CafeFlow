//! Regression tests for the money paths under concurrency.
//!
//! Two parallel payments used to pass the same "remaining" check because the
//! order row was read without a lock (READ COMMITTED), so one 120,000 rial bill
//! could be captured several times. The same race allowed five refunds of one
//! payment. `find_order` now takes `FOR UPDATE`, and these tests keep that
//! guarantee from slipping again.

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cafeflow_api::{AppState, Config, build_router};
use cafeflow_db::{DbConfig, SeedOptions};
use futures_util::future::join_all;
use sqlx::Row;
use tower::ServiceExt;

const ADMIN_PASSWORD: &str = "CafeFlow@1404";
const PARALLEL: usize = 8;

fn config(root: &Path) -> Config {
    Config {
        host: "127.0.0.1".to_string(),
        port: 0,
        api_prefix: "/api/v1".to_string(),
        production: false,
        web_root: root.join("public"),
        data_directory: root.to_path_buf(),
        backup_directory: root.join("backups"),
        session_cookie_name: "cafe_session".to_string(),
        session_ttl_hours: 1,
        session_cookie_secure: false,
        login_max_attempts: 5,
        login_lock_minutes: 15,
        db: DbConfig {
            database_url: String::new(),
            search_path: None,
            pool_max: 1,
            auto_migrate: false,
            data_directory: root.to_path_buf(),
        },
    }
}

async fn test_app() -> (axum::Router, sqlx::AnyPool, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("tempdir");
    let cfg = config(directory.path());
    let database = cafeflow_db::testing::database_for_test("payment_concurrency")
        .await
        .expect("db");
    cafeflow_db::seed_database(
        &database,
        &SeedOptions {
            admin_username: "admin".to_string(),
            admin_password: ADMIN_PASSWORD.to_string(),
            demo_staff: false,
            demo_menu: false,
        },
    )
    .await
    .expect("seed");
    for statement in [
        "INSERT INTO categories (id, name_fa, slug) VALUES ('cat-1', 'قهوه', 'coffee')",
        "INSERT INTO products (id, category_id, name_fa, search_key, base_price, prep_minutes) \
         VALUES ('product-1', 'cat-1', 'اسپرسو', 'espresso', 120000, 4)",
    ] {
        sqlx::query(statement)
            .execute(&database.pool)
            .await
            .expect("fixture");
    }
    let pool = database.pool.clone();
    let state = AppState::new(database, cfg);
    (build_router(state), pool, directory)
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .expect("body");
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

async fn login(app: &axum::Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "username": "admin", "password": ADMIN_PASSWORD })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("login");
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string()
}

async fn create_served_order(app: &axum::Router, cookie: &str) -> (String, i64) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/orders")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, cookie)
                .body(Body::from(
                    serde_json::json!({
                        "tableId": null,
                        "items": [{ "productId": "product-1", "quantity": 2 }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("create order");
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: serde_json::Value = serde_json::from_str(&body_text(response).await).unwrap();
    let id = created["id"].as_str().expect("id").to_string();
    let total = created["total"].as_i64().expect("total");
    assert_eq!(total, 240000);

    for to in ["preparing", "ready", "served"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/orders/{id}/transition"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, cookie)
                    .body(Body::from(serde_json::json!({ "to": to }).to_string()))
                    .unwrap(),
            )
            .await
            .expect("transition");
        assert_eq!(response.status(), StatusCode::OK, "transition to {to}");
    }
    (id, total)
}

async fn post_parallel(
    app: &axum::Router,
    cookie: &str,
    path: String,
    body: String,
) -> Vec<StatusCode> {
    let requests = (0..PARALLEL)
        .map(|_| {
            let app = app.clone();
            let cookie = cookie.to_string();
            let path = path.clone();
            let body = body.clone();
            tokio::spawn(async move {
                app.oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::COOKIE, cookie)
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .expect("request")
                .status()
            })
        })
        .collect::<Vec<_>>();
    join_all(requests)
        .await
        .into_iter()
        .map(|status| status.expect("task"))
        .collect()
}

#[tokio::test]
async fn concurrent_payments_never_overpay() {
    let (app, pool, _directory) = test_app().await;
    let cookie = login(&app).await;
    let (order_id, total) = create_served_order(&app, &cookie).await;

    let body = serde_json::json!({ "method": "cash", "amount": total }).to_string();
    let statuses = post_parallel(
        &app,
        &cookie,
        format!("/api/v1/orders/{order_id}/payments"),
        body,
    )
    .await;
    let accepted = statuses
        .iter()
        .filter(|status| **status == StatusCode::CREATED)
        .count();

    assert_eq!(
        accepted, 1,
        "exactly one payment may be accepted, got {statuses:?}"
    );

    let row = sqlx::query("SELECT paid_total, status FROM orders WHERE id = $1")
        .bind(&order_id)
        .fetch_one(&pool)
        .await
        .expect("order row");
    assert_eq!(row.get::<i64, _>("paid_total"), total);
    assert_eq!(row.get::<String, _>("status"), "paid");

    let row = sqlx::query("SELECT COUNT(*) AS n FROM payments WHERE order_id = $1")
        .bind(&order_id)
        .fetch_one(&pool)
        .await
        .expect("payments");
    assert_eq!(row.get::<i64, _>("n"), 1, "one payment row only");

    let row = sqlx::query("SELECT COUNT(*) AS n FROM bills WHERE order_id = $1")
        .bind(&order_id)
        .fetch_one(&pool)
        .await
        .expect("bills");
    assert_eq!(row.get::<i64, _>("n"), 1, "one bill per order");
}

#[tokio::test]
async fn concurrent_refunds_never_overrefund() {
    let (app, pool, _directory) = test_app().await;
    let cookie = login(&app).await;
    let (order_id, total) = create_served_order(&app, &cookie).await;

    let paid = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/orders/{order_id}/payments"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie)
                .body(Body::from(
                    serde_json::json!({ "method": "cash", "amount": total }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("payment");
    assert_eq!(paid.status(), StatusCode::CREATED);

    let body = serde_json::json!({
        "amount": total,
        "reason": "بازپرداخت آزمایشی",
        "method": "cash"
    })
    .to_string();
    let statuses = post_parallel(
        &app,
        &cookie,
        format!("/api/v1/orders/{order_id}/refunds"),
        body,
    )
    .await;
    let accepted = statuses
        .iter()
        .filter(|status| **status == StatusCode::CREATED)
        .count();

    assert_eq!(
        accepted, 1,
        "exactly one refund may be accepted, got {statuses:?}"
    );

    let row = sqlx::query("SELECT paid_total FROM orders WHERE id = $1")
        .bind(&order_id)
        .fetch_one(&pool)
        .await
        .expect("order row");
    assert_eq!(row.get::<i64, _>("paid_total"), 0);

    let row = sqlx::query(
        "SELECT COALESCE(SUM(CASE WHEN status = 'confirmed' THEN amount
                                  WHEN status = 'refunded' THEN -amount ELSE 0 END), 0) AS net
           FROM payments WHERE order_id = $1",
    )
    .bind(&order_id)
    .fetch_one(&pool)
    .await
    .expect("net");
    let net: i64 = row.get("net");
    assert_eq!(net, 0, "refunds may not exceed the payment");
}

#[tokio::test]
async fn concurrent_discounts_keep_one_audited_total() {
    let (app, pool, _directory) = test_app().await;
    let cookie = login(&app).await;
    let (order_id, total) = create_served_order(&app, &cookie).await;

    let body = serde_json::json!({ "amount": 10000, "reason": "تخفیف آزمایشی" }).to_string();
    let statuses = post_parallel(
        &app,
        &cookie,
        format!("/api/v1/orders/{order_id}/discount"),
        body,
    )
    .await;
    assert!(
        statuses
            .iter()
            .all(|status| *status == StatusCode::OK || *status == StatusCode::CONFLICT),
        "unexpected status: {statuses:?}"
    );

    let row = sqlx::query("SELECT total, discount_total FROM orders WHERE id = $1")
        .bind(&order_id)
        .fetch_one(&pool)
        .await
        .expect("order row");
    let total_now: i64 = row.get("total");
    let discount: i64 = row.get("discount_total");
    assert_eq!(total_now, total - discount);
    assert!((0..=total).contains(&discount));
}
