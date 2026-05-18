use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use uuid::Uuid;

/// Stored in JSON file. LlmNode is derived from this on load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    pub id: String,
    pub base_url: String,
    pub api_key: String,
    pub weight: usize,
    pub enabled: bool,
    #[serde(default)]
    pub default_model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LlmNode {
    pub id: String,
    pub base_url: String,
    pub api_key: String,
    pub weight: usize,
    pub enabled: bool,
    pub host: String,
    pub path_prefix: String,
    pub default_model: Option<String>,
    pub port: u16,
    pub use_tls: bool,
}

impl LlmNode {
    pub fn from_config(cfg: NodeConfig) -> anyhow::Result<Self> {
        let parsed = url::Url::parse(&cfg.base_url)?;
        let host = parsed.host_str().unwrap_or("").to_string();
        let port = parsed.port().unwrap_or_else(|| {
            if parsed.scheme() == "https" {
                443
            } else {
                80
            }
        });
        let use_tls = parsed.scheme() == "https";

        // Extract path prefix from base_url (e.g. "/anthropic")
        let path_prefix = {
            let p = parsed.path().trim_end_matches('/');
            if p.is_empty() { String::new() } else { p.to_string() }
        };

        Ok(LlmNode {
            id: cfg.id,
            base_url: cfg.base_url,
            api_key: cfg.api_key,
            weight: cfg.weight.max(1),
            enabled: cfg.enabled,
            host,
            path_prefix,
            default_model: cfg.default_model,
            port,
            use_tls,
        })
    }

    pub fn to_config(&self) -> NodeConfig {
        NodeConfig {
            id: self.id.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            weight: self.weight,
            enabled: self.enabled,
            default_model: self.default_model.clone(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct NodeStats {
    pub success_count: u64,
    pub failure_count: u64,
    pub active_requests: u64,
    pub total_requests: u64,
    pub http_error_count: u64,
    pub retry_count: u64,
    pub consecutive_failures: u64,
    pub avg_latency_ms: u64,
    last_success_count: u64,
}

#[derive(Debug, Clone)]
pub struct NodeAffinity {
    pub node_id: String,
    pub last_used: Instant,
}

/// TTL for session affinity cache entries.
const AFFINITY_TTL: Duration = Duration::from_secs(300);

pub struct UpstreamManager {
    nodes: RwLock<Vec<LlmNode>>,
    stats: RwLock<HashMap<String, NodeStats>>,
    agent_node_id: RwLock<Option<String>>,
    round_robin_counter: RwLock<usize>,
    config_path: String,
    /// affinity_key -> (node_id, last_used)
    affinity: RwLock<HashMap<String, NodeAffinity>>,
}

impl UpstreamManager {
    pub async fn new(config_path: &str) -> Arc<Self> {
        let manager = Arc::new(UpstreamManager {
            nodes: RwLock::new(Vec::new()),
            stats: RwLock::new(HashMap::new()),
            agent_node_id: RwLock::new(None),
            round_robin_counter: RwLock::new(0),
            config_path: config_path.to_string(),
            affinity: RwLock::new(HashMap::new()),
        });

        if let Err(e) = manager.load_from_file().await {
            tracing::warn!("failed to load config from {}: {}", config_path, e);
        }

        // Start background auto-tuning task
        let tuner = manager.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            loop {
                interval.tick().await;
                tuner.auto_tune().await;
            }
        });
        tracing::info!("auto-tune background task started (interval=15s)");

        // Start background affinity cache cleanup
        let cleaner = manager.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                cleaner.clean_affinity_cache().await;
            }
        });
        tracing::info!("affinity cache cleanup task started (interval=60s)");

        manager
    }

    async fn load_from_file(&self) -> anyhow::Result<()> {
        let path = self.config_path.clone();
        let data = tokio::task::spawn_blocking(move || std::fs::read_to_string(&path))
            .await
            .map_err(|e| anyhow::anyhow!("spawn blocking failed: {}", e))?;

        let data = data?;
        let configs: Vec<NodeConfig> = serde_json::from_str(&data)?;

        let mut nodes = self.nodes.write().await;
        let mut stats = self.stats.write().await;
        nodes.clear();
        stats.clear();

        for cfg in configs {
            let id = cfg.id.clone();
            match LlmNode::from_config(cfg) {
                Ok(node) => {
                    nodes.push(node);
                    stats.insert(id, NodeStats::default());
                }
                Err(e) => {
                    tracing::warn!("failed to parse node config: {}", e);
                }
            }
        }

        Ok(())
    }

    async fn save_to_file(&self) -> anyhow::Result<()> {
        let nodes = self.nodes.read().await;
        let configs: Vec<NodeConfig> = nodes.iter().map(|n| n.to_config()).collect();
        drop(nodes);

        let json = serde_json::to_string_pretty(&configs)?;
        let path = self.config_path.clone();

        tokio::task::spawn_blocking(move || std::fs::write(&path, json))
            .await
            .map_err(|e| anyhow::anyhow!("spawn blocking failed: {}", e))??;

        Ok(())
    }

    pub async fn add_node(
        &self,
        base_url: String,
        api_key: String,
        weight: usize,
        default_model: Option<String>,
    ) -> anyhow::Result<String> {
        let cfg = NodeConfig {
            id: Uuid::new_v4().to_string(),
            base_url,
            api_key,
            weight: weight.max(1),
            enabled: true,
            default_model,
        };
        let node = LlmNode::from_config(cfg)?;
        let id = node.id.clone();

        {
            let mut nodes = self.nodes.write().await;
            let mut stats = self.stats.write().await;
            nodes.push(node);
            stats.insert(id.clone(), NodeStats::default());
        }

        if let Err(e) = self.save_to_file().await {
            tracing::error!("failed to save config: {}", e);
        }

        Ok(id)
    }

    pub async fn remove_node(&self, id: &str) -> bool {
        let removed = {
            let mut nodes = self.nodes.write().await;
            let mut stats = self.stats.write().await;

            let before = nodes.len();
            nodes.retain(|n| n.id != id);
            stats.remove(id);

            nodes.len() < before
        };

        if removed {
            if let Err(e) = self.save_to_file().await {
                tracing::error!("failed to save config: {}", e);
            }
        }

        removed
    }

    pub async fn list_nodes(&self) -> Vec<(LlmNode, NodeStats)> {
        let nodes = self.nodes.read().await;
        let stats = self.stats.read().await;

        nodes
            .iter()
            .map(|n| {
                let s = stats.get(&n.id).cloned().unwrap_or_default();
                (n.clone(), s)
            })
            .collect()
    }

    pub async fn toggle_node(&self, id: &str) -> bool {
        let toggled = {
            let mut nodes = self.nodes.write().await;
            if let Some(n) = nodes.iter_mut().find(|n| n.id == id) {
                n.enabled = !n.enabled;
                true
            } else {
                false
            }
        };

        if toggled {
            if let Err(e) = self.save_to_file().await {
                tracing::error!("failed to save config: {}", e);
            }
        }

        toggled
    }

    pub async fn set_agent_node(&self, id: Option<String>) {
        let mut agent = self.agent_node_id.write().await;
        *agent = id;
        tracing::info!("agent node set to: {:?}", *agent);
    }

    pub async fn get_agent_node(&self) -> Option<LlmNode> {
        let agent = self.agent_node_id.read().await;
        if let Some(ref id) = *agent {
            let nodes = self.nodes.read().await;
            nodes.iter().find(|n| &n.id == id).cloned()
        } else {
            None
        }
    }

    pub async fn set_weight(&self, id: &str, weight: usize) -> bool {
        let updated = {
            let mut nodes = self.nodes.write().await;
            if let Some(n) = nodes.iter_mut().find(|n| n.id == id) {
                n.weight = weight.max(1);
                true
            } else {
                false
            }
        };

        if updated {
            if let Err(e) = self.save_to_file().await {
                tracing::error!("failed to save config: {}", e);
            }
        }

        updated
    }

    pub async fn get_node(&self, id: &str) -> Option<LlmNode> {
        let nodes = self.nodes.read().await;
        nodes.iter().find(|n| n.id == id).cloned()
    }

    /// Select a healthy upstream node using weighted round-robin with
    /// least-active-requests tie-breaking.
    pub async fn select_node(&self) -> Option<LlmNode> {
        self.select_node_internal(None, &[]).await
    }

    /// Select a node excluding the given node IDs (for retry logic).
    pub async fn select_node_excluding(&self, exclude: &[String]) -> Option<LlmNode> {
        self.select_node_internal(None, exclude).await
    }

    /// Select a node with session affinity. If `affinity_key` is provided and its
    /// cached node is healthy, return that node; otherwise fall back to normal
    /// selection and record the new binding.
    pub async fn select_node_with_affinity(
        &self,
        affinity_key: Option<&str>,
        exclude: &[String],
    ) -> Option<LlmNode> {
        let result = self.select_node_internal(affinity_key, exclude).await;

        if let (Some(key), Some(node)) = (affinity_key, &result) {
            let mut affinity = self.affinity.write().await;
            affinity.insert(
                key.to_string(),
                NodeAffinity {
                    node_id: node.id.clone(),
                    last_used: Instant::now(),
                },
            );
        }

        result
    }

    async fn select_node_internal(
        &self,
        affinity_key: Option<&str>,
        exclude: &[String],
    ) -> Option<LlmNode> {
        let nodes = self.nodes.read().await;
        let stats = self.stats.read().await;

        // If affinity key is provided, try to stick to the cached node first
        if let Some(key) = affinity_key {
            let affinity = self.affinity.read().await;
            if let Some(entry) = affinity.get(key) {
                if entry.last_used.elapsed() < AFFINITY_TTL {
                    let cached_node = nodes.iter().find(|n| n.id == entry.node_id);
                    if let Some(node) = cached_node {
                        if node.enabled
                            && !exclude.contains(&node.id)
                            && stats
                                .get(&node.id)
                                .map_or(true, |s| s.consecutive_failures < MAX_CONSECUTIVE_FAILURES)
                        {
                            tracing::info!(
                                "affinity hit: key={} -> node={} (cached)",
                                key,
                                &node.id[..8]
                            );
                            return Some(node.clone());
                        }
                    }
                }
            }
        }

        // Skip nodes with too many consecutive failures (cooldown)
        const MAX_CONSECUTIVE_FAILURES: u64 = 3;
        let healthy: Vec<&LlmNode> = nodes
            .iter()
            .filter(|n| {
                if !n.enabled {
                    return false;
                }
                if exclude.contains(&n.id) {
                    return false;
                }
                let s = stats.get(&n.id);
                match s {
                    Some(s) => s.consecutive_failures < MAX_CONSECUTIVE_FAILURES,
                    None => true,
                }
            })
            .collect();

        // If all nodes are in cooldown or excluded, fallback to all enabled nodes
        // (still excluding explicitly excluded ones)
        let candidates: Vec<&LlmNode> = if healthy.is_empty() {
            nodes
                .iter()
                .filter(|n| n.enabled && !exclude.contains(&n.id))
                .collect()
        } else {
            healthy
        };

        // If still empty, allow excluded nodes as last resort (they may recover)
        let candidates: Vec<&LlmNode> = if candidates.is_empty() && !exclude.is_empty() {
            nodes
                .iter()
                .filter(|n| n.enabled)
                .collect()
        } else {
            candidates
        };

        if candidates.is_empty() {
            return None;
        }

        let total_weight: usize = candidates.iter().map(|n| n.weight).sum();
        if total_weight == 0 {
            return None;
        }

        let mut counter = self.round_robin_counter.write().await;
        let mut pick = *counter % total_weight;
        *counter = (*counter + 1) % total_weight.max(1);
        drop(counter);

        let mut selected = candidates[0];
        for node in &candidates {
            if pick < node.weight {
                selected = node;
                break;
            }
            pick -= node.weight;
        }

        let selected_active = stats.get(&selected.id).map(|s| s.active_requests).unwrap_or(0);
        let mut best = selected;
        let mut best_active = selected_active;

        for node in &candidates {
            let active = stats.get(&node.id).map(|s| s.active_requests).unwrap_or(0);
            if active < best_active {
                best = node;
                best_active = active;
            }
        }

        if let Some(key) = affinity_key {
            tracing::info!(
                "affinity miss: key={} -> node={} (new binding)",
                key,
                &best.id[..8]
            );
        }

        Some(best.clone())
    }

    /// Remove expired entries from the affinity cache.
    pub async fn clean_affinity_cache(&self) {
        let mut affinity = self.affinity.write().await;
        let before = affinity.len();
        affinity.retain(|_k, v| v.last_used.elapsed() < AFFINITY_TTL);
        let after = affinity.len();
        if before != after {
            tracing::info!(
                "affinity cache cleaned: {} -> {} entries",
                before,
                after
            );
        }
    }

    /// Get current affinity cache size (for stats/debug).
    pub async fn affinity_cache_size(&self) -> usize {
        self.affinity.read().await.len()
    }

    pub async fn record_start(&self, node_id: &str) {
        let mut stats = self.stats.write().await;
        if let Some(s) = stats.get_mut(node_id) {
            s.active_requests += 1;
            s.total_requests += 1;
        }
    }

    pub async fn record_end(&self, node_id: &str, success: bool, latency_ms: u64) {
        let mut stats = self.stats.write().await;
        if let Some(s) = stats.get_mut(node_id) {
            if s.active_requests > 0 {
                s.active_requests -= 1;
            }
            if success {
                s.success_count += 1;
                s.consecutive_failures = 0;
                // Exponential moving average for latency
                if s.avg_latency_ms == 0 {
                    s.avg_latency_ms = latency_ms;
                } else {
                    s.avg_latency_ms = (s.avg_latency_ms * 7 + latency_ms) / 8;
                }
            } else {
                s.failure_count += 1;
                s.consecutive_failures += 1;
            }
        }
    }

    pub async fn record_http_error(&self, node_id: &str, _status: u16) {
        let mut stats = self.stats.write().await;
        if let Some(s) = stats.get_mut(node_id) {
            s.http_error_count += 1;
            // consecutive_failures is handled by record_end
        }
    }

    pub async fn record_retry(&self, node_id: &str) {
        let mut stats = self.stats.write().await;
        if let Some(s) = stats.get_mut(node_id) {
            s.retry_count += 1;
        }
    }

    /// Auto-tune node weights. If an agent node is set, uses AI for decisions;
    /// otherwise falls back to rule-based tuning.
    pub async fn auto_tune(&self) {
        if self.tune_with_ai().await { return; }
        let mut nodes = self.nodes.write().await;
        let mut stats = self.stats.write().await;

        for node in nodes.iter_mut() {
            if !node.enabled {
                continue;
            }
            if let Some(s) = stats.get_mut(&node.id) {
                let new_successes = s.success_count.saturating_sub(s.last_success_count);
                s.last_success_count = s.success_count;

                if s.consecutive_failures > 0 {
                    // Penalize failing nodes heavily
                    let penalty = (s.consecutive_failures as usize).min(node.weight - 1);
                    if penalty > 0 {
                        node.weight -= penalty;
                        tracing::info!(
                            "auto_tune: {} weight {} -> {} (consecutive_failures={})",
                            node.id, node.weight + penalty, node.weight, s.consecutive_failures
                        );
                    }
                } else if new_successes > 0 && s.avg_latency_ms < 3000 {
                    // Reward healthy fast nodes, up to max weight 10
                    if node.weight < 10 {
                        node.weight += 1;
                        tracing::info!(
                            "auto_tune: {} weight {} -> {} (successes={}, latency={}ms)",
                            node.id, node.weight - 1, node.weight, new_successes, s.avg_latency_ms
                        );
                    }
                }
            }
        }
        // Note: not saving to file on every tune cycle to reduce I/O
    }

    /// Use the agent node's AI to decide weight adjustments.
    /// Returns true if AI tuning was performed.
    async fn tune_with_ai(&self) -> bool {
        let agent = self.get_agent_node().await;
        let agent = match agent {
            Some(a) => a,
            None => return false,
        };

        // Collect stats snapshot
        let nodes_snapshot = {
            let nodes = self.nodes.read().await;
            nodes.clone()
        };
        let stats_snapshot = {
            let stats = self.stats.read().await;
            stats.clone()
        };

        // Build prompt describing current state
        let mut prompt = String::from(
            "You are a load-balancing AI. Given the following upstream node stats, suggest weight adjustments (1-10).\
             \nRespond ONLY with a JSON array of objects: [{\"id\":\"<node_id_prefix>\",\"weight\":<number>}].\
             \nRules: give higher weight to fast, reliable nodes; lower weight to slow or error-prone nodes; failing nodes to 1.\
             \n\nCurrent state:\n"
        );
        for node in &nodes_snapshot {
            if !node.enabled { continue; }
            let s = stats_snapshot.get(&node.id);
            prompt.push_str(&format!(
                "- {} (weight={}) success={} fail={} http_err={} retry={} consec_fail={} latency={}ms\n",
                &node.id[..8],
                node.weight,
                s.map_or(0, |s| s.success_count),
                s.map_or(0, |s| s.failure_count),
                s.map_or(0, |s| s.http_error_count),
                s.map_or(0, |s| s.retry_count),
                s.map_or(0, |s| s.consecutive_failures),
                s.map_or(0, |s| s.avg_latency_ms),
            ));
        }

        // Call agent node's AI
        let api_url = format!("{}://{}:{}{}/v1/messages",
            if agent.use_tls { "https" } else { "http" },
            agent.host, agent.port,
            agent.path_prefix);
        
        let client = Client::new();
        let body = serde_json::json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 200,
            "messages": [{"role": "user", "content": prompt}]
        });

        let resp = match client
            .post(&api_url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", agent.api_key))
            .json(&body)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("auto_tune AI call failed: {}", e);
                return false;
            }
        };

        let text = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("auto_tune AI response read failed: {}", e);
                return false;
            }
        };

        tracing::info!("auto_tune AI raw ({} chars): {}", text.len(), &text[..text.len().min(500)]);

        // Unwrap Anthropic response: extract content[0].text
        let inner_text = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("content")?.as_array()?.first()?.get("text")?.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| text.clone());

        // Extract JSON from response (look for [{"id":...}])
        let json_str = inner_text.find("```json")
            .and_then(|i| inner_text[i+7..].find("```").map(|j| &inner_text[i+7..i+7+j]))
            .or_else(|| inner_text.find("```").and_then(|i| inner_text[i+3..].find("```").map(|j| &inner_text[i+3..i+3+j])));
        let candidate = json_str.unwrap_or(&inner_text);

        if let Some(start) = candidate.find("[{") {
            if let Some(end) = candidate.rfind("}]") {
                let json = &candidate[start..=end+1];
                if let Ok(adjustments) = serde_json::from_str::<Vec<serde_json::Value>>(json) {
                    let mut nodes = self.nodes.write().await;
                    for adj in adjustments {
                        if let (Some(id_prefix), Some(w)) = (adj["id"].as_str(), adj["weight"].as_u64()) {
                            if let Some(node) = nodes.iter_mut().find(|n| n.id.starts_with(id_prefix)) {
                                let w = (w as usize).max(1).min(10);
                                if node.weight != w {
                                    tracing::info!(
                                        "auto_tune AI: {} weight {} -> {}",
                                        &node.id[..8], node.weight, w
                                    );
                                    node.weight = w;
                                }
                            }
                        }
                    }
                    return true;
                }
            }
        }

        tracing::warn!("auto_tune: failed to parse AI response");
        false
    }
}
