use async_trait::async_trait;
use bytes::Bytes;
use pingora_core::upstreams::peer::HttpPeer;
use pingora_core::Result;
use pingora_http::ResponseHeader;
use pingora_proxy::{FailToProxy, ProxyHttp, Session};
use std::sync::Arc;
use std::time::Instant;
use tracing::{error, info, warn};

use crate::upstream::UpstreamManager;

pub struct LlmProxy {
    pub upstream_manager: Arc<UpstreamManager>,
}

#[derive(Debug)]
pub struct RequestContext {
    pub node_id: String,
    pub start_time: Instant,
    pub default_model: Option<String>,
    pub request_body: Option<Vec<u8>>,
    pub attempted_nodes: Vec<String>,
    pub affinity_key: Option<String>,
}

#[async_trait]
impl ProxyHttp for LlmProxy {
    type CTX = RequestContext;

    fn new_ctx(&self) -> Self::CTX {
        RequestContext {
            node_id: String::new(),
            start_time: Instant::now(),
            default_model: None,
            attempted_nodes: Vec::new(),
            request_body: None,
            affinity_key: None,
        }
    }

    async fn request_filter(&self, session: &mut Session, ctx: &mut Self::CTX) -> Result<bool> {
        let path = session.req_header().uri.path();
        let method = session.req_header().method.to_string();
        info!("request {} {}", method, path);

        ctx.affinity_key = extract_affinity_key(session);
        if let Some(ref key) = ctx.affinity_key {
            info!("affinity key: {}", key);
        }

        Ok(false)
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let affinity_key = ctx.affinity_key.as_deref();
        let node = self
            .upstream_manager
            .select_node_with_affinity(affinity_key, &ctx.attempted_nodes)
            .await
            .ok_or_else(|| {
                pingora_core::Error::explain(
                    pingora_core::ErrorType::InternalError,
                    "no healthy upstream available after retries",
                )
            })?;

        // Reset body buffer for retry
        if !ctx.attempted_nodes.is_empty() {
            ctx.request_body = None;
        }

        ctx.node_id = node.id.clone();
        ctx.attempted_nodes.push(node.id.clone());
        self.upstream_manager.record_start(&node.id).await;

        info!(
            "proxying to upstream {} at {}:{} (attempt {})",
            node.id,
            node.host,
            node.port,
            ctx.attempted_nodes.len()
        );

        let peer = Box::new(HttpPeer::new(
            (node.host.as_str(), node.port),
            node.use_tls,
            node.host.clone(),
        ));
        Ok(peer)
    }

    async fn upstream_request_filter(
        &self,
        _session: &mut Session,
        upstream_request: &mut pingora_http::RequestHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let node = self.upstream_manager.get_node(&ctx.node_id).await;
        if let Some(node) = node {
            upstream_request
                .insert_header("Authorization", format!("Bearer {}", node.api_key))?;

            // Prepend path_prefix from base_url (e.g. "/anthropic") to request URI
            if !node.path_prefix.is_empty() {
                let current_path = upstream_request.uri.path().to_string();
                let query = upstream_request.uri.query().map(|q| format!("?{}", q)).unwrap_or_default();
                let new_path = format!("{}{}{}", node.path_prefix, current_path, query);
                if let Ok(uri) = new_path.parse() {
                    upstream_request.set_uri(uri);
                    info!(
                        "path prefix: {} -> {}",
                        current_path, new_path
                    );
                }
            }

            upstream_request.remove_header("Host");
            upstream_request.insert_header("Host", &node.host)?;

            info!("upstream headers: Host={}, auth injected", node.host);
        } else {
            error!("upstream node {} not found during request filter", ctx.node_id);
        }

        Ok(())
    }

    async fn request_body_filter(
        &self,
        _session: &mut Session,
        _body: &mut Option<Bytes>,
        _end_of_stream: bool,
        _ctx: &mut Self::CTX,
    ) -> Result<()> {
        // Pass through unchanged
        Ok(())
    }

    async fn response_filter(
        &self,
        _session: &mut Session,
        upstream_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let status = upstream_response.status.as_u16();
        info!(
            "upstream {} response status: {}",
            ctx.node_id, status
        );

        // Allow 100 Continue to pass through
        if status == 100 {
            return Ok(());
        }

        if !(200..300).contains(&status) {
            warn!(
                "upstream {} returned non-2xx status: {}, hiding from client",
                ctx.node_id, status
            );
            self.upstream_manager
                .record_http_error(&ctx.node_id, status)
                .await;

            let should_retry = matches!(
                status,
                429 | 500 | 502 | 503 | 504 | 505 | 507 | 508 | 509 | 510 | 511 | 598 | 599
            );

            if should_retry {
                info!(
                    "retrying: status {} is retryable, attempted {} nodes so far",
                    status,
                    ctx.attempted_nodes.len()
                );
                self.upstream_manager.record_retry(&ctx.node_id).await;
                let mut e = pingora_core::Error::explain(
                    pingora_core::ErrorType::HTTPStatus(status),
                    "upstream returned retryable error",
                );
                e.set_retry(true);
                return Err(e);
            }

            return Err(pingora_core::Error::explain(
                pingora_core::ErrorType::HTTPStatus(status),
                "upstream returned non-2xx status",
            ));
        }

        Ok(())
    }

    fn response_body_filter(
        &self,
        _session: &mut Session,
        body: &mut Option<Bytes>,
        _end_of_stream: bool,
        ctx: &mut Self::CTX,
    ) -> Result<Option<std::time::Duration>>
    where
        Self::CTX: Send + Sync,
    {
        // Log error response bodies for debugging
        if let Some(b) = body {
            if let Ok(text) = std::str::from_utf8(b) {
                if text.contains("\"error\"") {
                    warn!("upstream {} error body: {}", ctx.node_id, text);
                }
            }
        }
        Ok(None)
    }

    async fn fail_to_proxy(
        &self,
        session: &mut Session,
        _e: &pingora_core::Error,
        _ctx: &mut Self::CTX,
    ) -> FailToProxy {
        let _ = session.respond_error(503).await;
        FailToProxy {
            error_code: 0,
            can_reuse_downstream: false,
        }
    }

    async fn logging(
        &self,
        session: &mut Session,
        e: Option<&pingora_core::Error>,
        ctx: &mut Self::CTX,
    ) {
        let status = session
            .response_written()
            .map_or(0, |resp| resp.status.as_u16());
        let is_success = e.is_none() && (200..300).contains(&status);

        let duration = ctx.start_time.elapsed();
        self.upstream_manager
            .record_end(&ctx.node_id, is_success, duration.as_millis() as u64)
            .await;

        if ctx.attempted_nodes.len() > 1 {
            info!(
                "request to {} completed in {:?} status={} success={} attempts={}",
                ctx.node_id,
                duration,
                status,
                is_success,
                ctx.attempted_nodes.len()
            );
        } else {
            info!(
                "request to {} completed in {:?} status={} success={}",
                ctx.node_id, duration, status, is_success
            );
        }
    }
}

/// Replace the "model" field in a JSON body.
fn replace_model_in_body(body: &[u8], new_model: &str) -> anyhow::Result<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(body)?;
    if let Some(obj) = value.as_object_mut() {
        let old_model = obj.get("model").and_then(|v| v.as_str()).unwrap_or("(unknown)").to_string();
        obj.insert("model".to_string(), serde_json::Value::String(new_model.to_string()));
        info!(
            "model override: {} -> {}",
            old_model, new_model
        );
    }
    Ok(serde_json::to_vec(&value)?)
}

/// Extract an affinity key from the request.
/// Priority:
/// 1. `X-Session-Id` header (if present and non-empty)
/// 2. Hash of `Authorization` header (so same API key sticks to same node)
/// 3. Client IP address (fallback for clients without auth headers)
fn extract_affinity_key(session: &Session) -> Option<String> {
    let headers = &session.req_header().headers;

    // 1. Prefer explicit session id
    if let Some(val) = headers.get("X-Session-Id") {
        if let Ok(s) = val.to_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(format!("session:{}", trimmed));
            }
        }
    }

    // 2. Fall back to Authorization header hash
    if let Some(val) = headers.get("Authorization") {
        if let Ok(s) = val.to_str() {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            s.hash(&mut hasher);
            return Some(format!("auth:{}", hasher.finish()));
        }
    }

    // 3. Fall back to client IP address
    if let Some(addr) = session.client_addr() {
        if let Some(inet) = addr.as_inet() {
            return Some(format!("ip:{}", inet.ip()));
        }
    }

    None
}
