//! D53: SCIM 2.0 provisioning (RFC 7643 / 7644) under `/scim/v2`: an
//! identity provider (Entra ID, Okta, Keycloak, authentik…) creates,
//! deactivates and deletes accounts and pushes groups. It authenticates with
//! a regency API token whose account may do `scim.provision`. Writes go
//! through recorder like every command (D10); an answer waits until this
//! replica sees the write, so a read right after it finds it.
//!
//! SCIM accounts have no password: they sign in through OIDC or an LDAP
//! directory, `active: false` refuses those sign-ins, and the names of
//! their SCIM groups are external groups (mapped by `group_mappings`, D39).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{TimeZone, Utc};
use rand::RngCore;
use regencylib::messages::CommandBody;
use regencylib::model::{AccountKind, ScimGroupDoc, ScimLink, UserDoc};
use regencylib::policy::Resource;
use serde_json::{Value, json};
use tracing::warn;

use crate::api::Api;
use crate::auth::Caller;

const USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const GROUP_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
const LIST_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";
const ERROR_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:Error";
const PATCH_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:PatchOp";
const MAX_RESULTS: usize = 1000;
const WRITE_VISIBLE: Duration = Duration::from_secs(5);

pub fn router(api: Arc<Api>) -> Router {
    Router::new()
        .route("/ServiceProviderConfig", get(service_provider_config))
        .route("/ResourceTypes", get(resource_types))
        .route("/Schemas", get(schemas))
        .route("/Users", get(list_users).post(create_user))
        .route(
            "/Users/{id}",
            get(get_user)
                .put(replace_user)
                .patch(patch_user)
                .delete(delete_user),
        )
        .route("/Groups", get(list_groups).post(create_group))
        .route(
            "/Groups/{id}",
            get(get_group)
                .put(replace_group)
                .patch(patch_group)
                .delete(delete_group),
        )
        .with_state(api)
}

#[derive(Debug)]
pub struct ScimError {
    status: StatusCode,
    detail: String,
    scim_type: Option<&'static str>,
}

impl ScimError {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            scim_type: None,
        }
    }

    fn typed(status: StatusCode, scim_type: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            scim_type: Some(scim_type),
        }
    }

    fn invalid(detail: impl Into<String>) -> Self {
        Self::typed(StatusCode::BAD_REQUEST, "invalidValue", detail)
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "resource not found")
    }

    fn from_status(status: tonic::Status) -> Self {
        let code = match status.code() {
            tonic::Code::Unauthenticated => StatusCode::UNAUTHORIZED,
            tonic::Code::PermissionDenied => StatusCode::FORBIDDEN,
            tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition => {
                StatusCode::BAD_REQUEST
            }
            tonic::Code::NotFound => StatusCode::NOT_FOUND,
            tonic::Code::AlreadyExists => StatusCode::CONFLICT,
            tonic::Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(code, status.message().to_string())
    }
}

impl IntoResponse for ScimError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "schemas": [ERROR_SCHEMA],
            "status": self.status.as_u16().to_string(),
            "detail": self.detail,
        });
        if let Some(scim_type) = self.scim_type {
            body["scimType"] = scim_type.into();
        }
        scim_json(self.status, body)
    }
}

type Answer = Result<Response, ScimError>;

fn scim_json(status: StatusCode, body: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/scim+json")],
        body.to_string(),
    )
        .into_response()
}

async fn caller(api: &Api, headers: &HeaderMap) -> Result<Caller, ScimError> {
    let metadata = tonic::metadata::MetadataMap::from_headers(headers.clone());
    let mut caller = api
        .auth
        .authenticate(&metadata)
        .await
        .map_err(ScimError::from_status)?;
    caller.address = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("scim client")
        .to_string();
    // D44: provisioning is automatic, its change reference is SCIM itself
    caller.ticket.get_or_insert_with(|| "scim".to_string());
    api.allow(&caller, "scim.provision", &Resource::Settings)
        .map_err(ScimError::from_status)?;
    Ok(caller)
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

async fn publish(api: &Api, caller: &Caller, body: CommandBody) -> Result<(), ScimError> {
    api.publish_command(caller, &format!("scim:{}", new_id()), body)
        .await
        .map(|_| ())
        .map_err(ScimError::from_status)
}

/// Read-your-writes: until this replica's view shows the change.
async fn visible(what: impl Fn() -> bool) -> Result<(), ScimError> {
    let started = Instant::now();
    while !what() {
        if started.elapsed() > WRITE_VISIBLE {
            warn!("SCIM write accepted but not visible yet");
            return Err(ScimError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "accepted, not visible yet: read it again in a moment",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

fn rfc3339(at: i64) -> String {
    Utc.timestamp_opt(at, 0)
        .single()
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn body_json(bytes: &Bytes) -> Result<Value, ScimError> {
    serde_json::from_slice(bytes)
        .map_err(|e| ScimError::typed(StatusCode::BAD_REQUEST, "invalidSyntax", e.to_string()))
}

/// Entra ID sends booleans as `"True"` / `"False"`.
fn as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// `attr eq "value"` (the filters identity providers send); attribute
/// names and values compared without case.
fn parse_filter(filter: &str) -> Result<(String, String), ScimError> {
    let bad = || {
        ScimError::typed(
            StatusCode::BAD_REQUEST,
            "invalidFilter",
            format!("unsupported filter {filter}: only `attribute eq \"value\"`"),
        )
    };
    let mut parts = filter.trim().splitn(3, ' ');
    let (attribute, op, value) = (
        parts.next().ok_or_else(bad)?,
        parts.next().ok_or_else(bad)?,
        parts.next().ok_or_else(bad)?,
    );
    if !op.eq_ignore_ascii_case("eq") {
        return Err(bad());
    }
    let value = value
        .trim()
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .ok_or_else(bad)?
        .replace("\\\"", "\"");
    Ok((attribute.to_lowercase(), value))
}

#[derive(Debug, serde::Deserialize)]
pub struct ListQuery {
    filter: Option<String>,
    #[serde(rename = "startIndex")]
    start_index: Option<usize>,
    count: Option<usize>,
    #[serde(rename = "excludedAttributes")]
    excluded_attributes: Option<String>,
}

fn list_response(resources: Vec<Value>, query: &ListQuery) -> Response {
    let total = resources.len();
    let start = query.start_index.unwrap_or(1).max(1);
    let count = query.count.unwrap_or(100).min(MAX_RESULTS);
    let page: Vec<Value> = resources.into_iter().skip(start - 1).take(count).collect();
    scim_json(
        StatusCode::OK,
        json!({
            "schemas": [LIST_SCHEMA],
            "totalResults": total,
            "startIndex": start,
            "itemsPerPage": page.len(),
            "Resources": page,
        }),
    )
}

// --- users

/// What a SCIM client may set on an account.
#[derive(Debug, Clone, PartialEq)]
struct UserInput {
    user_name: String,
    external_id: Option<String>,
    display_name: String,
    active: bool,
    emails: Vec<String>,
}

fn user_input(resource: &Value) -> Result<UserInput, ScimError> {
    let user_name = resource["userName"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if user_name.is_empty()
        || user_name.contains(':')
        || user_name.chars().any(char::is_control)
        || user_name.len() > 256
    {
        return Err(ScimError::invalid(
            "userName: required, at most 256 characters, no ':'",
        ));
    }
    let name = &resource["name"];
    let display_name = resource["displayName"]
        .as_str()
        .or_else(|| name["formatted"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            [name["givenName"].as_str(), name["familyName"].as_str()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
        });
    let mut emails: Vec<(bool, String)> = resource["emails"]
        .as_array()
        .map(|emails| {
            emails
                .iter()
                .filter_map(|e| {
                    e["value"].as_str().map(|v| {
                        (
                            e.get("primary").and_then(as_bool).unwrap_or(false),
                            v.to_string(),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    emails.sort_by_key(|(primary, _)| !primary);
    Ok(UserInput {
        user_name,
        external_id: resource["externalId"].as_str().map(str::to_string),
        display_name,
        active: resource.get("active").and_then(as_bool).unwrap_or(true),
        emails: emails.into_iter().map(|(_, e)| e).collect(),
    })
}

fn user_resource(api: &Api, user: &UserDoc) -> Value {
    let link = user.scim.as_ref().expect("SCIM account");
    let groups: Vec<Value> = api
        .view
        .scim_groups()
        .into_iter()
        .filter(|g| g.members.contains(&link.id))
        .map(|g| json!({"value": g.id, "display": g.display_name}))
        .collect();
    let mut resource = json!({
        "schemas": [USER_SCHEMA],
        "id": link.id,
        "userName": user.name,
        "displayName": link.display_name,
        "active": !user.disabled,
        "emails": link.emails.iter().enumerate()
            .map(|(i, e)| json!({"value": e, "primary": i == 0}))
            .collect::<Vec<_>>(),
        "groups": groups,
        "meta": {
            "resourceType": "User",
            "created": rfc3339(link.created_at),
            "lastModified": rfc3339(link.updated_at),
            "location": format!("/scim/v2/Users/{}", link.id),
        },
    });
    if let Some(external_id) = &link.external_id {
        resource["externalId"] = external_id.clone().into();
    }
    resource
}

fn scim_user(api: &Api, id: &str) -> Result<UserDoc, ScimError> {
    api.view
        .user_by_scim_id(id)
        .ok_or_else(ScimError::not_found)
}

async fn service_provider_config() -> Response {
    scim_json(
        StatusCode::OK,
        json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
            "patch": {"supported": true},
            "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
            "filter": {"supported": true, "maxResults": MAX_RESULTS},
            "changePassword": {"supported": false},
            "sort": {"supported": false},
            "etag": {"supported": false},
            "authenticationSchemes": [{
                "type": "oauthbearertoken",
                "name": "API token",
                "description": "A regency API token of an account allowed scim.provision",
                "primary": true,
            }],
        }),
    )
}

async fn resource_types() -> Response {
    let types = vec![
        json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
            "id": "User", "name": "User", "endpoint": "/Users", "schema": USER_SCHEMA}),
        json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
            "id": "Group", "name": "Group", "endpoint": "/Groups", "schema": GROUP_SCHEMA}),
    ];
    list_response(
        types,
        &ListQuery {
            filter: None,
            start_index: None,
            count: None,
            excluded_attributes: None,
        },
    )
}

async fn schemas() -> Response {
    let attribute = |name: &str, kind: &str, mutability: &str, uniqueness: &str| {
        json!({"name": name, "type": kind, "multiValued": false, "required": name == "userName" || name == "displayName",
            "caseExact": false, "mutability": mutability, "returned": "default", "uniqueness": uniqueness})
    };
    let schemas = vec![
        json!({"id": USER_SCHEMA, "name": "User", "attributes": [
            attribute("userName", "string", "immutable", "server"),
            attribute("displayName", "string", "readWrite", "none"),
            attribute("active", "boolean", "readWrite", "none"),
            attribute("externalId", "string", "readWrite", "none"),
            {"name": "emails", "type": "complex", "multiValued": true, "required": false, "mutability": "readWrite", "returned": "default"},
            {"name": "groups", "type": "complex", "multiValued": true, "required": false, "mutability": "readOnly", "returned": "default"},
        ]}),
        json!({"id": GROUP_SCHEMA, "name": "Group", "attributes": [
            attribute("displayName", "string", "readWrite", "server"),
            attribute("externalId", "string", "readWrite", "none"),
            {"name": "members", "type": "complex", "multiValued": true, "required": false, "mutability": "readWrite", "returned": "default"},
        ]}),
    ];
    list_response(
        schemas,
        &ListQuery {
            filter: None,
            start_index: None,
            count: None,
            excluded_attributes: None,
        },
    )
}

async fn list_users(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Answer {
    caller(&api, &headers).await?;
    let filter = query.filter.as_deref().map(parse_filter).transpose()?;
    let mut users: Vec<UserDoc> = api
        .view
        .users()
        .into_iter()
        .filter(|u| u.scim.is_some())
        .filter(|u| match &filter {
            None => true,
            Some((attribute, value)) => {
                let link = u.scim.as_ref().expect("SCIM account");
                match attribute.as_str() {
                    "username" => u.name.eq_ignore_ascii_case(value),
                    "externalid" => link.external_id.as_deref() == Some(value.as_str()),
                    "id" => link.id == *value,
                    "displayname" => link.display_name.eq_ignore_ascii_case(value),
                    _ => false,
                }
            }
        })
        .collect();
    users.sort_by(|a, b| a.name.cmp(&b.name));
    let resources = users.iter().map(|u| user_resource(&api, u)).collect();
    Ok(list_response(resources, &query))
}

async fn get_user(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    caller(&api, &headers).await?;
    let user = scim_user(&api, &id)?;
    Ok(scim_json(StatusCode::OK, user_resource(&api, &user)))
}

fn account(input: &UserInput, link: ScimLink, groups: BTreeSet<String>) -> UserDoc {
    UserDoc {
        name: input.user_name.clone(),
        account: AccountKind::User,
        password_hash: None,
        tokens: Vec::new(),
        groups,
        disabled: !input.active,
        bootstrap: false,
        sessions_after: None,
        mfa: None,
        password_changed_at: None,
        password_history: Vec::new(),
        must_change_password: false,
        kind: None,
        scim: Some(link),
    }
}

async fn create_user(State(api): State<Arc<Api>>, headers: HeaderMap, body: Bytes) -> Answer {
    let caller = caller(&api, &headers).await?;
    let input = user_input(&body_json(&body)?)?;
    if api.view.user(&input.user_name).is_some() {
        return Err(ScimError::typed(
            StatusCode::CONFLICT,
            "uniqueness",
            format!("an account named {} exists", input.user_name),
        ));
    }
    let now = Utc::now().timestamp();
    let link = ScimLink {
        id: new_id(),
        external_id: input.external_id.clone(),
        display_name: input.display_name.clone(),
        emails: input.emails.clone(),
        created_at: now,
        updated_at: now,
    };
    let id = link.id.clone();
    publish(
        &api,
        &caller,
        CommandBody::UserUpsert(account(&input, link, BTreeSet::new())),
    )
    .await?;
    visible(|| api.view.user_by_scim_id(&id).is_some()).await?;
    let user = scim_user(&api, &id)?;
    Ok(scim_json(StatusCode::CREATED, user_resource(&api, &user)))
}

/// Write `input` over the SCIM account `current`.
async fn update_user(api: &Api, caller: &Caller, current: UserDoc, input: UserInput) -> Answer {
    if input.user_name != current.name {
        return Err(ScimError::typed(
            StatusCode::BAD_REQUEST,
            "mutability",
            "userName cannot change: delete the account and create it again",
        ));
    }
    let link = current.scim.clone().expect("SCIM account");
    let id = link.id.clone();
    let updated = ScimLink {
        external_id: input.external_id.clone(),
        display_name: input.display_name.clone(),
        emails: input.emails.clone(),
        updated_at: Utc::now().timestamp().max(link.updated_at + 1),
        ..link
    };
    let updated_at = updated.updated_at;
    let mut user = account(&input, updated, current.groups.clone());
    user.mfa = current.mfa;
    user.tokens = current.tokens;
    user.sessions_after = current.sessions_after;
    publish(api, caller, CommandBody::UserUpsert(user)).await?;
    visible(|| {
        api.view
            .user_by_scim_id(&id)
            .and_then(|u| u.scim)
            .is_some_and(|l| l.updated_at >= updated_at)
    })
    .await?;
    let user = scim_user(api, &id)?;
    Ok(scim_json(StatusCode::OK, user_resource(api, &user)))
}

async fn replace_user(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    let current = scim_user(&api, &id)?;
    let input = user_input(&body_json(&body)?)?;
    update_user(&api, &caller, current, input).await
}

async fn patch_user(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    let current = scim_user(&api, &id)?;
    let mut resource = user_resource(&api, &current);
    for operation in operations(&body_json(&body)?)? {
        patch_resource(&mut resource, &operation)?;
    }
    let input = user_input(&resource)?;
    update_user(&api, &caller, current, input).await
}

async fn delete_user(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    let user = scim_user(&api, &id)?;
    publish(
        &api,
        &caller,
        CommandBody::UserDelete {
            name: user.name.clone(),
        },
    )
    .await?;
    visible(|| api.view.user_by_scim_id(&id).is_none()).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// --- PATCH (RFC 7644 3.5.2)

#[derive(Debug, Clone, PartialEq)]
struct Operation {
    op: String,
    path: Option<String>,
    value: Option<Value>,
}

fn operations(body: &Value) -> Result<Vec<Operation>, ScimError> {
    if !body["schemas"]
        .as_array()
        .is_some_and(|s| s.iter().any(|v| v == PATCH_SCHEMA))
    {
        return Err(ScimError::typed(
            StatusCode::BAD_REQUEST,
            "invalidSyntax",
            "a PatchOp request is expected",
        ));
    }
    body["Operations"]
        .as_array()
        .ok_or_else(|| ScimError::typed(StatusCode::BAD_REQUEST, "invalidSyntax", "no Operations"))?
        .iter()
        .map(|o| {
            let op = o["op"].as_str().unwrap_or_default().to_lowercase();
            if !["add", "replace", "remove"].contains(&op.as_str()) {
                return Err(ScimError::typed(
                    StatusCode::BAD_REQUEST,
                    "invalidSyntax",
                    format!("unknown op {}", o["op"]),
                ));
            }
            Ok(Operation {
                op,
                path: o["path"].as_str().map(str::to_string),
                value: o.get("value").cloned(),
            })
        })
        .collect()
}

/// A path: `attr`, `attr.sub`, or `attr[filter]` / `attr[filter].sub` with
/// a filter `key eq "value"`.
struct PatchPath {
    attribute: String,
    filter: Option<(String, String)>,
    sub: Option<String>,
}

fn patch_path(path: &str) -> Result<PatchPath, ScimError> {
    let path = path
        .strip_prefix(USER_SCHEMA)
        .or_else(|| path.strip_prefix(GROUP_SCHEMA))
        .map(|p| p.trim_start_matches(':'))
        .unwrap_or(path);
    let (head, sub) = match path.find('[') {
        Some(open) => {
            let close = path
                .find(']')
                .filter(|close| *close > open)
                .ok_or_else(|| {
                    ScimError::typed(StatusCode::BAD_REQUEST, "invalidPath", path.to_string())
                })?;
            let filter = parse_filter(&path[open + 1..close])?;
            let sub = path[close + 1..].strip_prefix('.').map(str::to_string);
            return Ok(PatchPath {
                attribute: path[..open].to_string(),
                filter: Some(filter),
                sub,
            });
        }
        None => match path.split_once('.') {
            Some((head, sub)) => (head.to_string(), Some(sub.to_string())),
            None => (path.to_string(), None),
        },
    };
    Ok(PatchPath {
        attribute: head,
        filter: None,
        sub,
    })
}

/// The key of `object` naming `name` (attribute names ignore case).
fn key_of(object: &serde_json::Map<String, Value>, name: &str) -> String {
    object
        .keys()
        .find(|k| k.eq_ignore_ascii_case(name))
        .cloned()
        .unwrap_or_else(|| name.to_string())
}

fn matches(item: &Value, (key, value): &(String, String)) -> bool {
    item.as_object().is_some_and(|object| {
        object.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case(key) && v.as_str().is_some_and(|v| v.eq_ignore_ascii_case(value))
        })
    })
}

fn patch_resource(resource: &mut Value, operation: &Operation) -> Result<(), ScimError> {
    let object = resource.as_object_mut().expect("resources are objects");
    let Some(path) = &operation.path else {
        // no path: the value's attributes, merged
        if operation.op == "remove" {
            return Err(ScimError::typed(
                StatusCode::BAD_REQUEST,
                "noTarget",
                "remove needs a path",
            ));
        }
        let Some(Value::Object(values)) = &operation.value else {
            return Err(ScimError::invalid(
                "an operation without path takes an object",
            ));
        };
        for (name, value) in values {
            if let Some((head, sub)) = name.split_once('.') {
                let key = key_of(object, head);
                let target = object.entry(key).or_insert_with(|| json!({}));
                if let Some(target) = target.as_object_mut() {
                    target.insert(sub.to_string(), value.clone());
                }
            } else if operation.op == "add" && value.is_array() {
                let key = key_of(object, name);
                let target = object.entry(key).or_insert_with(|| json!([]));
                if let (Some(target), Some(items)) = (target.as_array_mut(), value.as_array()) {
                    target.extend(items.iter().cloned());
                }
            } else {
                let key = key_of(object, name);
                object.insert(key, value.clone());
            }
        }
        return Ok(());
    };
    let path = patch_path(path)?;
    let key = key_of(object, &path.attribute);
    match (&path.filter, &path.sub, operation.op.as_str()) {
        (None, None, "remove") => {
            match (&operation.value, object.get_mut(&key)) {
                // remove these items of a multi-valued attribute
                (Some(Value::Array(items)), Some(Value::Array(current))) => {
                    current.retain(|c| !items.iter().any(|i| i["value"] == c["value"]));
                }
                _ => {
                    object.remove(&key);
                }
            }
        }
        (None, None, op) => {
            let value = operation
                .value
                .clone()
                .ok_or_else(|| ScimError::invalid("no value"))?;
            match (op, object.get_mut(&key), &value) {
                ("add", Some(Value::Array(current)), Value::Array(items)) => {
                    for item in items {
                        if !current.iter().any(|c| c["value"] == item["value"]) {
                            current.push(item.clone());
                        }
                    }
                }
                _ => {
                    object.insert(key, value);
                }
            }
        }
        (None, Some(sub), op) => {
            let target = object.entry(key).or_insert_with(|| json!({}));
            let Some(target) = target.as_object_mut() else {
                return Err(ScimError::typed(
                    StatusCode::BAD_REQUEST,
                    "invalidPath",
                    "not a complex attribute",
                ));
            };
            if op == "remove" {
                target.remove(sub);
            } else {
                target.insert(
                    sub.clone(),
                    operation
                        .value
                        .clone()
                        .ok_or_else(|| ScimError::invalid("no value"))?,
                );
            }
        }
        (Some(filter), sub, op) => {
            let items = object.entry(key).or_insert_with(|| json!([]));
            let Some(items) = items.as_array_mut() else {
                return Err(ScimError::typed(
                    StatusCode::BAD_REQUEST,
                    "invalidPath",
                    "not a multi-valued attribute",
                ));
            };
            match (sub, op) {
                (None, "remove") => items.retain(|item| !matches(item, filter)),
                (Some(sub), "remove") => {
                    for item in items.iter_mut().filter(|item| matches(item, filter)) {
                        if let Some(item) = item.as_object_mut() {
                            item.remove(sub);
                        }
                    }
                }
                (sub, _) => {
                    let value = operation
                        .value
                        .clone()
                        .ok_or_else(|| ScimError::invalid("no value"))?;
                    if !items.iter().any(|item| matches(item, filter)) {
                        items.push(json!({ filter.0.clone(): filter.1.clone() }));
                    }
                    for item in items.iter_mut().filter(|item| matches(item, filter)) {
                        match (sub, item.as_object_mut()) {
                            (Some(sub), Some(item)) => {
                                item.insert(sub.clone(), value.clone());
                            }
                            (None, _) => *item = value.clone(),
                            (Some(_), None) => {}
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

// --- groups

fn group_resource(api: &Api, group: &ScimGroupDoc, members: bool) -> Value {
    let mut resource = json!({
        "schemas": [GROUP_SCHEMA],
        "id": group.id,
        "displayName": group.display_name,
        "meta": {
            "resourceType": "Group",
            "created": rfc3339(group.created_at),
            "lastModified": rfc3339(group.updated_at),
            "location": format!("/scim/v2/Groups/{}", group.id),
        },
    });
    if members {
        resource["members"] = group
            .members
            .iter()
            .filter_map(|id| api.view.user_by_scim_id(id).map(|u| (id, u)))
            .map(|(id, user)| json!({"value": id, "display": user.name}))
            .collect::<Vec<_>>()
            .into();
    }
    if let Some(external_id) = &group.external_id {
        resource["externalId"] = external_id.clone().into();
    }
    resource
}

struct GroupInput {
    display_name: String,
    external_id: Option<String>,
    members: BTreeSet<String>,
}

fn group_input(resource: &Value) -> Result<GroupInput, ScimError> {
    let display_name = resource["displayName"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if display_name.is_empty() || display_name.len() > 256 {
        return Err(ScimError::invalid(
            "displayName: required, at most 256 characters",
        ));
    }
    Ok(GroupInput {
        display_name,
        external_id: resource["externalId"].as_str().map(str::to_string),
        members: resource["members"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter_map(|m| m["value"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn same_name_elsewhere(api: &Api, display_name: &str, id: &str) -> Result<(), ScimError> {
    if api
        .view
        .scim_groups()
        .iter()
        .any(|g| g.id != id && g.display_name.eq_ignore_ascii_case(display_name))
    {
        return Err(ScimError::typed(
            StatusCode::CONFLICT,
            "uniqueness",
            format!("a group named {display_name} exists"),
        ));
    }
    Ok(())
}

async fn list_groups(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Answer {
    caller(&api, &headers).await?;
    let filter = query.filter.as_deref().map(parse_filter).transpose()?;
    let members = !query.excluded_attributes.as_deref().is_some_and(|e| {
        e.split(',')
            .any(|a| a.trim().eq_ignore_ascii_case("members"))
    });
    let resources = api
        .view
        .scim_groups()
        .into_iter()
        .filter(|g| match &filter {
            None => true,
            Some((attribute, value)) => match attribute.as_str() {
                "displayname" => g.display_name.eq_ignore_ascii_case(value),
                "externalid" => g.external_id.as_deref() == Some(value.as_str()),
                "id" => g.id == *value,
                _ => false,
            },
        })
        .map(|g| group_resource(&api, &g, members))
        .collect();
    Ok(list_response(resources, &query))
}

async fn get_group(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    caller(&api, &headers).await?;
    let group = api.view.scim_group(&id).ok_or_else(ScimError::not_found)?;
    Ok(scim_json(
        StatusCode::OK,
        group_resource(&api, &group, true),
    ))
}

async fn write_group(
    api: &Api,
    caller: &Caller,
    group: ScimGroupDoc,
    status: StatusCode,
) -> Answer {
    same_name_elsewhere(api, &group.display_name, &group.id)?;
    let (id, updated_at) = (group.id.clone(), group.updated_at);
    publish(api, caller, CommandBody::UserScimGroup(group)).await?;
    visible(|| {
        api.view
            .scim_group(&id)
            .is_some_and(|g| g.updated_at >= updated_at)
    })
    .await?;
    let group = api.view.scim_group(&id).ok_or_else(ScimError::not_found)?;
    Ok(scim_json(status, group_resource(api, &group, true)))
}

async fn create_group(State(api): State<Arc<Api>>, headers: HeaderMap, body: Bytes) -> Answer {
    let caller = caller(&api, &headers).await?;
    let input = group_input(&body_json(&body)?)?;
    let now = Utc::now().timestamp();
    let group = ScimGroupDoc {
        id: new_id(),
        display_name: input.display_name,
        external_id: input.external_id,
        members: input.members,
        created_at: now,
        updated_at: now,
    };
    write_group(&api, &caller, group, StatusCode::CREATED).await
}

fn replaced(current: ScimGroupDoc, input: GroupInput) -> ScimGroupDoc {
    ScimGroupDoc {
        display_name: input.display_name,
        external_id: input.external_id,
        members: input.members,
        updated_at: Utc::now().timestamp().max(current.updated_at + 1),
        ..current
    }
}

async fn replace_group(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    let current = api.view.scim_group(&id).ok_or_else(ScimError::not_found)?;
    let input = group_input(&body_json(&body)?)?;
    write_group(&api, &caller, replaced(current, input), StatusCode::OK).await
}

async fn patch_group(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    let current = api.view.scim_group(&id).ok_or_else(ScimError::not_found)?;
    // members as stored (ids), not only those whose account exists yet
    let mut resource = group_resource(&api, &current, false);
    resource["members"] = current
        .members
        .iter()
        .map(|id| json!({"value": id}))
        .collect::<Vec<_>>()
        .into();
    for operation in operations(&body_json(&body)?)? {
        patch_resource(&mut resource, &operation)?;
    }
    let input = group_input(&resource)?;
    write_group(&api, &caller, replaced(current, input), StatusCode::OK).await
}

async fn delete_group(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    let caller = caller(&api, &headers).await?;
    api.view.scim_group(&id).ok_or_else(ScimError::not_found)?;
    publish(
        &api,
        &caller,
        CommandBody::UserScimGroupDelete { id: id.clone() },
    )
    .await?;
    visible(|| api.view.scim_group(&id).is_none()).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(resource: &mut Value, operations: Value) {
        let body = json!({"schemas": [PATCH_SCHEMA], "Operations": operations});
        for operation in operations_of(&body) {
            patch_resource(resource, &operation).unwrap();
        }
    }

    fn operations_of(body: &Value) -> Vec<Operation> {
        operations(body).unwrap()
    }

    #[test]
    fn filters_are_equalities() {
        assert_eq!(
            parse_filter(r#"userName eq "Alice@Example.com""#).unwrap(),
            ("username".to_string(), "Alice@Example.com".to_string())
        );
        assert!(parse_filter(r#"userName sw "a""#).is_err());
        assert!(parse_filter("userName eq alice").is_err());
    }

    #[test]
    fn users_read_like_identity_providers_send_them() {
        let input = user_input(&json!({
            "userName": "alice@example.com",
            "name": {"givenName": "Alice", "familyName": "Martin"},
            "active": "False",
            "emails": [{"value": "a@home"}, {"value": "alice@example.com", "primary": true}],
            "externalId": "00u1",
        }))
        .unwrap();
        assert_eq!(input.display_name, "Alice Martin");
        assert!(!input.active);
        assert_eq!(input.emails, ["alice@example.com", "a@home"]);
        assert!(user_input(&json!({"userName": "a:b"})).is_err());
        assert!(user_input(&json!({})).is_err());
    }

    #[test]
    fn entra_and_okta_patches_apply() {
        let mut user = json!({"userName": "alice", "active": true, "displayName": "A",
            "emails": [{"value": "old@example.com", "type": "work"}]});
        // Entra ID: path + string boolean
        patch(
            &mut user,
            json!([{"op": "Replace", "path": "active", "value": "False"}]),
        );
        assert!(!user_input(&user).unwrap().active);
        // Okta: no path, an object
        patch(
            &mut user,
            json!([{"op": "replace", "value": {"active": true, "displayName": "Alice"}}]),
        );
        let input = user_input(&user).unwrap();
        assert!(input.active);
        assert_eq!(input.display_name, "Alice");
        // a filtered path
        patch(
            &mut user,
            json!([{"op": "replace", "path": "emails[type eq \"work\"].value", "value": "new@example.com"}]),
        );
        assert_eq!(user_input(&user).unwrap().emails, ["new@example.com"]);
        patch(&mut user, json!([{"op": "remove", "path": "displayName"}]));
        assert_eq!(user_input(&user).unwrap().display_name, "");
    }

    #[test]
    fn group_member_patches_apply() {
        let mut group = json!({"displayName": "sre", "members": [{"value": "u1"}]});
        patch(
            &mut group,
            json!([{"op": "add", "path": "members", "value": [{"value": "u2"}, {"value": "u1"}]}]),
        );
        assert_eq!(group_input(&group).unwrap().members.len(), 2);
        patch(
            &mut group,
            json!([{"op": "remove", "path": "members[value eq \"u1\"]"}]),
        );
        let members: Vec<String> = group_input(&group).unwrap().members.into_iter().collect();
        assert_eq!(members, ["u2"]);
        // Entra ID: remove with a value list
        patch(
            &mut group,
            json!([{"op": "Remove", "path": "members", "value": [{"value": "u2"}]}]),
        );
        assert!(group_input(&group).unwrap().members.is_empty());
        patch(
            &mut group,
            json!([{"op": "replace", "value": {"displayName": "platform", "members": [{"value": "u3"}]}}]),
        );
        let input = group_input(&group).unwrap();
        assert_eq!(input.display_name, "platform");
        assert_eq!(input.members.len(), 1);
    }

    #[test]
    fn a_patch_needs_its_schema_and_known_ops() {
        assert!(operations(&json!({"Operations": []})).is_err());
        assert!(
            operations(&json!({"schemas": [PATCH_SCHEMA], "Operations": [{"op": "move"}]}))
                .is_err()
        );
    }
}
