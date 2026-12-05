//! Contract tests: the permission registry, the user/role/permission
//! extractors, the guards and the shared-secret gate answer as Python's
//! `authz`, `auth.guards` and `api.dependencies.auth`.
//!
//! `tests/fixtures/authz.json` is recorded by
//! `scripts/python_authz_fixtures.py` from a FastAPI app built with the
//! Python SDK. The router below has the same routes, users, orders and
//! rules; every request case compares status, `content-type`,
//! `www-authenticate`, `cache-control` and the raw body.
#![cfg(all(feature = "api", feature = "auth"))]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{FromRequestParts, Path, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get};
use axum::{Extension, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, RequireXTokenError, RequireXTokenOptions, TokenAuth, TokenOptions,
    register_exception_handlers, require_x_token,
};
use tempest_rust_sdk::auth::{
    FlagGuard, GuardException, GuardOptions, JwtOptions, JwtUser, JwtUserAuth, JwtUserOptions,
    JwtUtils, PermissionAuth, PermissionOptions, PermissionToken, RoleAuth, RoleOptions, RoleToken,
    make_flag_guard, make_value_guard, require_active, require_admin, require_authenticated,
};
use tempest_rust_sdk::authz::{
    AuthUser, PermissionChecker, PermissionCheckerOptions, PermissionFuture, PermissionObject,
    PermissionRegistry, Permitted, UserGetter, object_getter,
};
use tempest_rust_sdk::{
    AppError, AppException, ForbiddenException, NotFoundException, UnauthorizedException,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/authz.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

#[derive(Debug, Clone, Deserialize)]
struct User {
    id: String,
    is_active: bool,
    is_admin: bool,
    permissions: Vec<String>,
    is_staff: bool,
    plan: Option<String>,
}

impl AuthUser for User {
    fn is_active(&self) -> bool {
        self.is_active
    }

    fn is_admin(&self) -> bool {
        self.is_admin
    }

    fn permissions(&self) -> HashSet<String> {
        self.permissions.iter().cloned().collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Order {
    owner_id: String,
    status: String,
}

type Users = Arc<HashMap<String, User>>;
type Orders = Arc<HashMap<String, Order>>;

fn users(fixtures: &Value) -> Users {
    Arc::new(serde_json::from_value(fixtures["users"].clone()).expect("users"))
}

fn orders(fixtures: &Value) -> Orders {
    Arc::new(serde_json::from_value(fixtures["orders"].clone()).expect("orders"))
}

fn order_of(object: Option<&PermissionObject>) -> Option<&Order> {
    object.and_then(|object| object.downcast_ref::<Order>())
}

fn owner_deletes(user: &User, object: Option<&PermissionObject>) -> bool {
    order_of(object).is_some_and(|order| order.owner_id == user.id)
}

fn open_orders(_user: &User, object: Option<&PermissionObject>) -> bool {
    order_of(object).is_some_and(|order| order.status == "open")
}

fn staff_reads_reports<'a>(
    user: &'a User,
    _object: Option<&'a PermissionObject>,
) -> PermissionFuture<'a, bool> {
    Box::pin(async move {
        tokio::task::yield_now().await;
        user.is_staff
    })
}

fn plan_permissions(user: &User) -> PermissionFuture<'_, HashSet<String>> {
    Box::pin(async move {
        tokio::task::yield_now().await;
        user.plan
            .iter()
            .map(|plan| format!("plan.{plan}"))
            .collect()
    })
}

fn build_registry() -> PermissionRegistry<User> {
    let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
    registry.register("order.delete", owner_deletes);
    registry.register("order.*", open_orders);
    registry.register_async("report.view", staff_reads_reports);
    registry
}

fn build_custom_registry() -> PermissionRegistry<User> {
    let mut registry: PermissionRegistry<User> =
        PermissionRegistry::from_predicates(|user: &User| user.is_staff, plan_permissions);
    registry.register("order.delete", owner_deletes);
    registry
}

fn optional<'a, T>(map: &'a HashMap<String, T>, key: &Value) -> Option<&'a T> {
    key.as_str().map(|key| &map[key])
}

#[tokio::test]
async fn patterns_match_as_python() {
    let fixtures: Value = fixtures();
    let (users, orders): (Users, Orders) = (users(&fixtures), orders(&fixtures));
    let cases: &Vec<Value> = fixtures["matches"].as_array().expect("matches");
    assert_eq!(cases.len(), 72);
    for case in cases {
        let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
        registry.register(case["pattern"].as_str().expect("pattern"), |_, _| true);
        let order: &Order = &orders["c"];
        let granted: bool = registry
            .has_perm(
                Some(&users["4"]),
                case["permission"].as_str().expect("permission"),
                Some(order),
            )
            .await;
        assert_eq!(Value::from(granted), case["expected"], "{case}");
    }
}

#[tokio::test]
async fn has_perm_matches_python() {
    let fixtures: Value = fixtures();
    let (users, orders): (Users, Orders) = (users(&fixtures), orders(&fixtures));
    let registries: HashMap<&str, PermissionRegistry<User>> = HashMap::from([
        ("default", build_registry()),
        ("custom", build_custom_registry()),
    ]);
    let cases: &Vec<Value> = fixtures["has_perm"].as_array().expect("has_perm");
    assert_eq!(cases.len(), 280);
    for case in cases {
        let registry: &PermissionRegistry<User> =
            &registries[case["registry"].as_str().expect("registry")];
        let object: Option<&PermissionObject> =
            optional(&orders, &case["object"]).map(|order| order as &PermissionObject);
        let granted: bool = registry
            .has_perm(
                optional(&users, &case["user"]),
                case["permission"].as_str().expect("permission"),
                object,
            )
            .await;
        assert_eq!(Value::from(granted), case["expected"], "{case}");
    }
}

#[tokio::test]
async fn check_permission_matches_python() {
    let fixtures: Value = fixtures();
    let users: Users = users(&fixtures);
    let registry: PermissionRegistry<User> = build_registry();
    for case in fixtures["check_permission"].as_array().expect("cases") {
        let outcome: Result<(), AppError> = registry
            .check_permission(
                optional(&users, &case["user"]),
                case["permission"].as_str().expect("permission"),
                None,
                case["message"].as_str(),
            )
            .await;
        let actual: Value = match outcome {
            Ok(()) => json!({"ok": true}),
            Err(error) => {
                json!({"ok": false, "status": error.status_code, "code": error.code, "detail": error.message})
            }
        };
        let mut expected: Value = case.clone();
        for key in ["user", "permission", "message"] {
            expected.as_object_mut().expect("case").remove(key);
        }
        assert_eq!(actual, expected, "{case}");
    }
}

#[test]
fn require_x_token_matches_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["x_token"].as_array().expect("x_token") {
        let secret: &str = case["secret"].as_str().expect("secret");
        let allow_unauthenticated: bool = case["allow_unauthenticated"].as_bool().expect("allow");
        let actual: Value = if case.get("factory").is_some() {
            match TokenAuth::new(
                secret,
                TokenOptions {
                    allow_unauthenticated,
                    ..TokenOptions::default()
                },
            ) {
                Ok(_) => json!({"ok": true}),
                Err(error) => json!({"value_error": error.to_string()}),
            }
        } else {
            let mut options: RequireXTokenOptions = RequireXTokenOptions {
                allow_unauthenticated,
                ..RequireXTokenOptions::default()
            };
            if let Some(message) = case["error_message"].as_str() {
                message.clone_into(&mut options.error_message);
            }
            match require_x_token(secret, case["token"].as_str().expect("token"), &options) {
                Ok(()) => json!({"ok": true}),
                Err(RequireXTokenError::EmptySecret(error)) => {
                    json!({"value_error": error.to_string()})
                }
                Err(RequireXTokenError::Unauthorized(error)) => {
                    json!({"unauthorized": error.message})
                }
            }
        };
        assert_eq!(actual, case["outcome"], "{case}");
    }
}

#[derive(Debug, AppException)]
#[app_exception(parent = ForbiddenException, code = "USER_IS_NOT_ADMIN", message = "Somente administradores")]
struct UserIsNotAdminError;

#[derive(Debug, AppException)]
#[app_exception(parent = UnauthorizedException, code = "LOGIN_REQUIRED", message = "Faça login")]
struct LoginRequiredError;

#[derive(Debug, AppException)]
#[app_exception(parent = ForbiddenException, code = "USER_IS_NOT_STAFF", message = "Somente equipe")]
struct UserIsNotStaffError;

#[derive(Debug, AppException)]
#[app_exception(parent = ForbiddenException, code = "PLAN_NOT_ALLOWED", message = "Plano sem acesso")]
struct PlanNotAllowedError;

const NOT_ADMIN: GuardException = || UserIsNotAdminError.into();
const LOGIN_REQUIRED: GuardException = || LoginRequiredError.into();
const NOT_STAFF: GuardException = || UserIsNotStaffError.into();

fn user_auth(tokens: &Arc<JwtUtils>, users: &Users, options: JwtUserOptions) -> JwtUserAuth<User> {
    let users: Users = Arc::clone(users);
    JwtUserAuth::new(
        Arc::clone(tokens),
        move |subject: Value| {
            let users: Users = Arc::clone(&users);
            async move {
                if subject.is_null() {
                    return Ok(users.get("1").cloned());
                }
                if subject == "13" {
                    return Err(UnauthorizedException {
                        message: Some("Conta bloqueada".to_owned()),
                        ..UnauthorizedException::default()
                    }
                    .into());
                }
                Ok(subject.as_str().and_then(|id| users.get(id)).cloned())
            }
        },
        options,
    )
}

async fn me(JwtUser(user): JwtUser<User>) -> Json<Value> {
    Json(json!({"user": user.id}))
}

async fn soft_me(user: Option<JwtUser<User>>) -> Json<Value> {
    Json(json!({"user": user.map(|JwtUser(user)| user.id)}))
}

async fn role_ok(_: RoleToken) -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn permission_ok(_: PermissionToken) -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn checked_ok(_: Permitted<User>) -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn gate_ok() -> Json<Value> {
    Json(json!({"ok": true}))
}

fn guard_route(guard: FlagGuard<User>) -> axum::routing::MethodRouter {
    get(move |user: Option<JwtUser<User>>| async move {
        guard(user.map(|JwtUser(user)| user)).map(|user| Json(json!({"user": user.id})))
    })
}

fn guard<F>(check: F) -> FlagGuard<User>
where
    F: Fn(Option<User>) -> Result<User, AppError> + Send + Sync + 'static,
{
    Arc::new(check)
}

fn role_gate(
    tokens: &Arc<JwtUtils>,
    required: &[&str],
    options: RoleOptions,
) -> Extension<RoleAuth> {
    Extension(RoleAuth::new(
        Arc::clone(tokens),
        required.iter().copied(),
        options,
    ))
}

fn x_token(secret: &str, options: TokenOptions) -> TokenAuth {
    TokenAuth::new(secret, options).expect("secret")
}

fn checker(
    permission: &str,
    get_user: UserGetter<User>,
    registry: &Arc<PermissionRegistry<User>>,
    orders: Option<&Orders>,
    forbidden_message: Option<&str>,
) -> Extension<PermissionChecker<User>> {
    let get_object = orders.map(|orders| {
        let orders: Orders = Arc::clone(orders);
        object_getter(move |parts| {
            let orders: Orders = Arc::clone(&orders);
            Box::pin(async move {
                let Path(id): Path<String> = Path::from_request_parts(parts, &())
                    .await
                    .map_err(|_| AppError::default())?;
                if id == "none" {
                    return Ok(None);
                }
                let order: Order = orders.get(&id).cloned().ok_or_else(|| NotFoundException {
                    message: Some("Order not found".to_owned()),
                    ..NotFoundException::default()
                })?;
                Ok(Some(Box::new(order) as Box<PermissionObject>))
            })
        })
    });
    Extension(PermissionChecker::new(
        permission,
        get_user,
        Arc::clone(registry),
        PermissionCheckerOptions {
            get_object,
            forbidden_message: forbidden_message.map(str::to_owned),
        },
    ))
}

fn build_app(fixtures: &Value) -> Router {
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(
        fixtures["secret"].as_str().expect("secret"),
        JwtOptions::default(),
    ));
    let (users, orders): (Users, Orders) = (users(fixtures), orders(fixtures));
    let x_secret: &str = fixtures["x_secret"].as_str().expect("x_secret");
    let registry: Arc<PermissionRegistry<User>> = Arc::new(build_registry());
    let roles = |required: &[&str], options: RoleOptions| role_gate(&tokens, required, options);
    let perms = |require_all: bool| {
        Extension(PermissionAuth::new(
            Arc::clone(&tokens),
            ["orders:read", "orders:write"],
            PermissionOptions {
                require_all,
                ..PermissionOptions::default()
            },
        ))
    };
    let all: RoleOptions = RoleOptions {
        require_all: true,
        ..RoleOptions::default()
    };
    let routes: Router = Router::new()
        .route("/me", get(me))
        .route("/me/soft", get(soft_me))
        .route(
            "/me/claim",
            get(me).route_layer(Extension(user_auth(
                &tokens,
                &users,
                JwtUserOptions {
                    subject_claim: "uid".to_owned(),
                    error_message: "Faça login".to_owned(),
                    ..JwtUserOptions::default()
                },
            ))),
        )
        .route(
            "/me/cookie",
            get(me).route_layer(Extension(user_auth(
                &tokens,
                &users,
                JwtUserOptions {
                    cookie_name: Some("access_token".to_owned()),
                    ..JwtUserOptions::default()
                },
            ))),
        )
        .route(
            "/roles/any",
            get(role_ok).route_layer(roles(&["admin", "staff"], RoleOptions::default())),
        )
        .route(
            "/roles/all",
            get(role_ok).route_layer(roles(&["admin", "staff"], all.clone())),
        )
        .route(
            "/roles/custom",
            get(role_ok).route_layer(roles(
                &["ops"],
                RoleOptions {
                    roles_claim: "groups".to_owned(),
                    unauthorized_message: "Sem token".to_owned(),
                    forbidden_message: "Papel insuficiente".to_owned(),
                    ..RoleOptions::default()
                },
            )),
        )
        .route(
            "/roles/odd",
            get(role_ok).route_layer(roles(
                &["1", "True", "None", "['admin']", "1.5", "{'a': 1}"],
                RoleOptions::default(),
            )),
        )
        .route(
            "/roles/none",
            get(role_ok).route_layer(roles(&[], RoleOptions::default())),
        )
        .route("/roles/none-all", get(role_ok).route_layer(roles(&[], all)))
        .route("/perms", get(permission_ok).route_layer(perms(true)))
        .route("/perms/any", get(permission_ok).route_layer(perms(false)))
        .merge(x_token_routes(x_secret))
        .merge(guard_routes())
        .merge(checker_routes(&registry, &orders))
        .layer(Extension(user_auth(
            &tokens,
            &users,
            JwtUserOptions::default(),
        )));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

fn x_token_routes(x_secret: &str) -> Router {
    Router::new()
        .route(
            "/x-token",
            get(gate_ok).route_layer(x_token(x_secret, TokenOptions::default())),
        )
        .route(
            "/x-token/custom",
            get(gate_ok).route_layer(x_token(
                x_secret,
                TokenOptions {
                    header_name: "X-Api-Key".to_owned(),
                    error_message: "Chave inválida".to_owned(),
                    ..TokenOptions::default()
                },
            )),
        )
        .route(
            "/x-token/open",
            get(gate_ok).route_layer(x_token(
                "",
                TokenOptions {
                    allow_unauthenticated: true,
                    ..TokenOptions::default()
                },
            )),
        )
        .route(
            "/x-token/blank",
            get(gate_ok).route_layer(x_token(
                "  ",
                TokenOptions {
                    allow_unauthenticated: true,
                    ..TokenOptions::default()
                },
            )),
        )
        .route(
            "/x-token/raises",
            get(|| async {
                Err::<Json<Value>, AppError>(
                    NotFoundException {
                        message: Some("Sumiu".to_owned()),
                        ..NotFoundException::default()
                    }
                    .into(),
                )
            })
            .route_layer(x_token(x_secret, TokenOptions::default())),
        )
}

fn guard_routes() -> Router {
    Router::new()
        .route(
            "/guards/authenticated",
            guard_route(guard(|user| require_authenticated(user, None))),
        )
        .route(
            "/guards/authenticated-custom",
            guard_route(guard(|user| {
                require_authenticated(user, Some(LOGIN_REQUIRED))
            })),
        )
        .route(
            "/guards/active",
            guard_route(guard(|user| require_active(user, GuardOptions::default()))),
        )
        .route(
            "/guards/admin",
            guard_route(guard(|user| require_admin(user, GuardOptions::default()))),
        )
        .route(
            "/guards/admin-custom",
            guard_route(guard(|user| {
                require_admin(
                    user,
                    GuardOptions {
                        exception: Some(NOT_ADMIN),
                        unauthenticated: Some(LOGIN_REQUIRED),
                    },
                )
            })),
        )
        .route(
            "/guards/active-custom",
            guard_route(guard(|user| {
                require_active(
                    user,
                    GuardOptions {
                        exception: Some(NOT_ADMIN),
                        ..GuardOptions::default()
                    },
                )
            })),
        )
        .route(
            "/guards/staff",
            guard_route(make_flag_guard(
                |user: &User| user.is_staff,
                NOT_STAFF,
                None,
            )),
        )
        .route(
            "/guards/staff-custom",
            guard_route(make_flag_guard(
                |user: &User| user.is_staff,
                NOT_STAFF,
                Some(LOGIN_REQUIRED),
            )),
        )
        .route(
            "/guards/plan",
            guard_route(make_value_guard(
                |user: &User| user.plan.clone(),
                ["pro".to_owned(), "team".to_owned()],
                || PlanNotAllowedError.into(),
                None,
            )),
        )
}

fn checker_routes(registry: &Arc<PermissionRegistry<User>>, orders: &Orders) -> Router {
    Router::new()
        .route(
            "/orders/{order_id}",
            delete(checked_ok).route_layer(checker(
                "order.delete",
                JwtUser::getter(),
                registry,
                Some(orders),
                None,
            )),
        )
        .route(
            "/orders/{order_id}/read",
            delete(checked_ok).route_layer(checker(
                "order.read",
                JwtUser::getter(),
                registry,
                Some(orders),
                None,
            )),
        )
        .route(
            "/orders",
            delete(checked_ok).route_layer(checker(
                "order.create",
                JwtUser::getter(),
                registry,
                None,
                Some("Não pode criar"),
            )),
        )
        .route(
            "/soft-orders/{order_id}",
            delete(checked_ok).route_layer(checker(
                "order.delete",
                JwtUser::soft_getter(),
                registry,
                Some(orders),
                None,
            )),
        )
}

fn latin1(value: &Value) -> HeaderValue {
    let bytes: Vec<u8> = value
        .as_str()
        .expect("header value")
        .chars()
        .map(|character| u8::try_from(u32::from(character)).expect("latin-1"))
        .collect();
    HeaderValue::from_bytes(&bytes).expect("header value")
}

async fn send(app: Router, case: &Value) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder()
        .method(case.get("method").and_then(Value::as_str).unwrap_or("GET"))
        .uri(case["path"].as_str().expect("path"));
    if let Some(headers) = case.get("request_headers").and_then(Value::as_object) {
        for (name, value) in headers {
            request = request.header(name, latin1(value));
        }
    }
    if let Some(headers) = case.get("header_list").and_then(Value::as_array) {
        for pair in headers {
            request = request.header(pair[0].as_str().expect("name"), latin1(&pair[1]));
        }
    }
    for (key, name) in [("authorization", "authorization"), ("cookie", "cookie")] {
        if let Some(value) = case.get(key) {
            request = request.header(name, latin1(value));
        }
    }
    let response: Response = app
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("infallible")
        .into_response();
    let status: StatusCode = response.status();
    let headers: HeaderMap = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        headers,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
    )
}

/// Cases where the Rust answer deviates on purpose (D11).
const DEVIATIONS: [&str; 1] = ["/x-token non-ascii"];

#[tokio::test]
async fn responses_match_python() {
    let fixtures: Value = fixtures();
    let app: Router = build_app(&fixtures);
    let cases: &Vec<Value> = fixtures["cases"].as_array().expect("cases");
    assert!(cases.len() > 250);
    let mut failures: Vec<String> = Vec::new();
    for case in cases {
        let name: &str = case["name"].as_str().expect("name");
        if DEVIATIONS.contains(&name) {
            continue;
        }
        let (status, headers, body) = send(app.clone(), case).await;
        let expected_status: u64 = case["status"].as_u64().expect("status");
        if u64::from(status.as_u16()) != expected_status {
            failures.push(format!("{name}: status {status} != {expected_status}"));
        }
        for (key, expected) in case["headers"].as_object().expect("headers") {
            let actual: Value = headers.get(key).map_or(Value::Null, |value| {
                Value::from(value.to_str().expect("ascii header"))
            });
            if &actual != expected {
                failures.push(format!("{name}: header {key} {actual} != {expected}"));
            }
        }
        let expected_body: &str = case["body"].as_str().expect("body");
        if body != expected_body {
            failures.push(format!("{name}: body {body} != {expected_body}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn a_non_ascii_x_token_is_a_401_not_python_500() {
    let fixtures: Value = fixtures();
    let case: &Value = fixtures["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| case["name"] == DEVIATIONS[0])
        .expect("case");
    assert_eq!(case["status"], 500);
    let (status, _, body) = send(build_app(&fixtures), case).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body,
        r#"{"detail":"Invalid or missing token","code":"UNAUTHORIZED","details":{}}"#
    );
}

#[tokio::test]
async fn no_store_also_reaches_a_handler_that_builds_its_own_response() {
    let gate: TokenAuth = x_token("s", TokenOptions::default());
    let app: Router = Router::new().route(
        "/raw",
        get(|| async { (StatusCode::OK, "raw").into_response() }).route_layer(gate),
    );
    let request: Request = Request::builder()
        .uri("/raw")
        .header("x-token", "s")
        .body(Body::empty())
        .expect("request");
    let response: Response = app.oneshot(request).await.expect("infallible");
    assert_eq!(response.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn without_the_extensions_the_extractors_answer_500() {
    let app: Router = register_exception_handlers(
        Router::new()
            .route("/me", get(me))
            .route("/soft", get(soft_me))
            .route("/roles", get(role_ok))
            .route("/perms", get(permission_ok))
            .route("/checked", get(checked_ok)),
        ExceptionHandlerOptions::default(),
    );
    for path in ["/me", "/soft", "/roles", "/perms", "/checked"] {
        let request: Request = Request::builder()
            .uri(path)
            .body(Body::empty())
            .expect("request");
        let response: Response = app.clone().oneshot(request).await.expect("infallible");
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path}"
        );
    }
}

#[tokio::test]
async fn clear_drops_every_rule() {
    let fixtures: Value = fixtures();
    let (users, orders): (Users, Orders) = (users(&fixtures), orders(&fixtures));
    let mut registry: PermissionRegistry<User> = build_registry();
    let order: &Order = &orders["b"];
    assert!(
        registry
            .has_perm(Some(&users["4"]), "order.read", Some(order))
            .await
    );
    registry.clear();
    assert!(
        !registry
            .has_perm(Some(&users["4"]), "order.read", Some(order))
            .await
    );
    let registry: PermissionRegistry<User> =
        PermissionRegistry::new().with_superuser(|user: &User| user.is_staff);
    assert!(registry.has_perm(Some(&users["4"]), "anything", None).await);
}
