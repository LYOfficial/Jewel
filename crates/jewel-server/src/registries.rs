// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::registries::{RegistryCatalog, RegistryChange};

// An internally tagged enum also accepts positional sequences. Require a
// JSON object, forwarding the map directly so duplicate fields stay visible.
pub(super) struct Object<T>(pub(super) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("registry change object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Object<T>, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

fn response(catalog: RegistryCatalog) -> Response {
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(catalog),
    )
        .into_response()
}

/// List credential metadata and the last committed operation. Human superadmins only.
#[utoipa::path(get, path = "/api/v1/admin/registries", operation_id = "list_registries", tag = "Administration",
    responses((status = 200, body = RegistryCatalog)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .registries(session)
        .await
        .map(response)
        .map_err(store_error)
}

/// Save, rotate or remove one exact repository's pull credential without contacting the registry.
#[utoipa::path(post, path = "/api/v1/admin/registries", operation_id = "change_registry", tag = "Administration",
    request_body = RegistryChange, responses((status = 200, body = RegistryCatalog),
    (status = 400, description = "Invalid repository, operation or credentials"),
    (status = 404, description = "Unknown repository credential"),
    (status = 409, description = "Stale catalog, reused operation or catalog full"),
    (status = 500, description = "Read the catalog to confirm the operation before continuing")))]
pub(super) async fn change(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(Object(change)): Json<Object<RegistryChange>>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let key = configured_master_key().map_err(store_error)?;
    store
        .change_registry(session, &change, &key)
        .await
        .map(response)
        .map_err(|err| match err {
            StoreError::Conflict => api_error::response(StatusCode::CONFLICT, "registry_changed"),
            other => store_error(other),
        })
}
