use http::{Response, StatusCode};
use rhaf_portal_core::reconnect::discover_and_publish;
use wanaku_infra::registry::{ForwardDiscoveryRequest, ForwardPublicationError};
use wanaku_types::credentials::binding::NormalizedOrigin;
use wanaku_types::feature::HttpContext;
use wanaku_types::http_response::{json_err, json_ok};
use wanaku_types::registry::ForwardEntry;

use super::forwards::ForwardService;

impl ForwardService {
    pub(super) async fn dispatch_raw_forward(
        &self,
        ctx: &HttpContext<'_>,
    ) -> Option<Response<Vec<u8>>> {
        if ctx.method != "POST" {
            return None;
        }
        let path = ctx.path.strip_prefix("/api/v1/forwards")?;
        match path {
            "" | "/" => Some(self.create_raw_forward(ctx.body, ctx.query).await),
            _ => {
                let name = path.strip_prefix('/')?.strip_suffix("/refreshes")?;
                if name.contains('/') {
                    return None;
                }
                Some(self.refresh_raw_forward(name).await)
            }
        }
    }

    async fn create_raw_forward(
        &self,
        body: Option<&str>,
        query: Option<&str>,
    ) -> Response<Vec<u8>> {
        let request = match self.begin_raw_registration(body, query) {
            Ok(request) => request,
            Err((status, message)) => return json_err(status, &message),
        };
        match Box::pin(discover_and_publish(
            request,
            &self.broker,
            self.audit_sink.as_deref(),
        ))
        .await
        {
            Ok(update) => json_ok(&serde_json::json!({
                "forward": update.forward,
                "tools_discovered": update.counts.tools,
                "resources_discovered": update.counts.resources,
                "prompts_discovered": update.counts.prompts,
            })),
            Err(error) => publication_error(&error),
        }
    }

    fn begin_raw_registration(
        &self,
        body: Option<&str>,
        query: Option<&str>,
    ) -> Result<ForwardDiscoveryRequest, (StatusCode, String)> {
        let body =
            body.ok_or_else(|| (StatusCode::BAD_REQUEST, "request body required".to_owned()))?;
        let forward: ForwardEntry = serde_json::from_str(body).map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid forward JSON: {error}"),
            )
        })?;
        NormalizedOrigin::from_address(&forward.address)
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
        let replace = form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .any(|(key, value)| key == "replace" && value == "true");
        self.lifecycle
            .registry()
            .begin_forward_registration(forward, replace)
            .map_err(|error| (publication_status(&error), error.to_string()))
    }

    async fn refresh_raw_forward(&self, name: &str) -> Response<Vec<u8>> {
        let Some(request) = self.lifecycle.registry().begin_forward_refresh(name) else {
            return json_err(StatusCode::NOT_FOUND, &format!("forward not found: {name}"));
        };
        match Box::pin(discover_and_publish(
            request,
            &self.broker,
            self.audit_sink.as_deref(),
        ))
        .await
        {
            Ok(update) => json_ok(&serde_json::json!({
                "refreshed": name,
                "tools_discovered": update.counts.tools,
                "resources_discovered": update.counts.resources,
                "prompts_discovered": update.counts.prompts,
            })),
            Err(error) => publication_error(&error),
        }
    }
}

fn publication_error(error: &ForwardPublicationError) -> Response<Vec<u8>> {
    json_err(publication_status(error), &error.to_string())
}

const fn publication_status(error: &ForwardPublicationError) -> StatusCode {
    match error {
        ForwardPublicationError::AlreadyExists(_) | ForwardPublicationError::Stale(_) => {
            StatusCode::CONFLICT
        }
        ForwardPublicationError::InvalidNamespace(_) => StatusCode::BAD_REQUEST,
        ForwardPublicationError::ReplacementFailed(_) => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, Response, StatusCode};
    use serde_json::Value;
    use wanaku_types::feature::HttpContext;

    use crate::management::tests::service;

    #[tokio::test]
    async fn raw_discovery_keeps_response_shapes_and_failed_replacement() -> anyhow::Result<()> {
        let service = service();
        let headers = HeaderMap::new();
        let body = r#"{"name":"remote","address":"http://127.0.0.1:1/mcp","credentialBindings":{"discovery":"missing"}}"#;
        let collection = "/api/v1/forwards/";
        let refresh = "/api/v1/forwards/remote/refreshes";
        for (path, query, request, status) in [
            (collection, None, Some(body), StatusCode::OK),
            (collection, None, Some(body), StatusCode::CONFLICT),
            (
                collection,
                Some("%72eplace=true"),
                Some(body),
                StatusCode::BAD_GATEWAY,
            ),
            (refresh, None, None, StatusCode::OK),
        ] {
            let response = service
                .dispatch(&HttpContext::new("POST", path, query, request, &headers))
                .await;
            assert_eq!(response.status(), status);
            if status == StatusCode::OK {
                verify_response(&response, path == collection)?;
            }
        }
        Ok(())
    }

    fn verify_response(response: &Response<Vec<u8>>, create: bool) -> anyhow::Result<()> {
        let value: Value = serde_json::from_slice(response.body())?;
        let data = &value["data"];
        assert_eq!(data["tools_discovered"], 0);
        assert_eq!(data["resources_discovered"], 0);
        assert_eq!(data["prompts_discovered"], 0);
        if create {
            assert_eq!(data["forward"]["available"], false);
        } else {
            assert_eq!(data["refreshed"], "remote");
        }
        Ok(())
    }
}
