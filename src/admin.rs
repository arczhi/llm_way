use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Html,
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::upstream::{NodeStats, UpstreamManager};

#[derive(Deserialize)]
pub struct AddNodeRequest {
    base_url: String,
    api_key: String,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default = "default_weight")]
    weight: usize,
}

fn default_weight() -> usize {
    1
}

#[derive(Serialize)]
pub struct AddNodeResponse {
    id: String,
}

#[derive(Serialize)]
pub struct NodeResponse {
    id: String,
    base_url: String,
    host: String,
    port: u16,
    use_tls: bool,
    weight: usize,
    enabled: bool,
    stats: NodeStatsResponse,
}

#[derive(Serialize)]
pub struct NodeStatsResponse {
    success_count: u64,
    failure_count: u64,
    active_requests: u64,
    total_requests: u64,
    http_error_count: u64,
    retry_count: u64,
    consecutive_failures: u64,
    avg_latency_ms: u64,
}

#[derive(Serialize)]
pub struct StatsSummary {
    total_nodes: usize,
    total_success: u64,
    total_failure: u64,
    total_active: u64,
    agent_node_id: Option<String>,
    nodes: Vec<NodeResponse>,
}

impl From<&(crate::upstream::LlmNode, NodeStats)> for NodeResponse {
    fn from((node, stats): &(crate::upstream::LlmNode, NodeStats)) -> Self {
        NodeResponse {
            id: node.id.clone(),
            base_url: node.base_url.clone(),
            host: node.host.clone(),
            port: node.port,
            use_tls: node.use_tls,
            weight: node.weight,
            enabled: node.enabled,
            stats: NodeStatsResponse {
                success_count: stats.success_count,
                failure_count: stats.failure_count,
                active_requests: stats.active_requests,
                total_requests: stats.total_requests,
                http_error_count: stats.http_error_count,
                retry_count: stats.retry_count,
                consecutive_failures: stats.consecutive_failures,
                avg_latency_ms: stats.avg_latency_ms,
            },
        }
    }
}

async fn list_upstreams(
    State(manager): State<Arc<UpstreamManager>>,
) -> Result<Json<Vec<NodeResponse>>, StatusCode> {
    let nodes = manager.list_nodes().await;
    let resp: Vec<NodeResponse> = nodes.iter().map(|n| n.into()).collect();
    Ok(Json(resp))
}

async fn add_upstream(
    State(manager): State<Arc<UpstreamManager>>,
    Json(req): Json<AddNodeRequest>,
) -> Result<Json<AddNodeResponse>, StatusCode> {
    match manager.add_node(req.base_url, req.api_key, req.weight, req.default_model).await {
        Ok(id) => Ok(Json(AddNodeResponse { id })),
        Err(e) => {
            tracing::error!("failed to add upstream: {}", e);
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

async fn remove_upstream(
    State(manager): State<Arc<UpstreamManager>>,
    Path(id): Path<String>,
) -> StatusCode {
    if manager.remove_node(&id).await {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn toggle_upstream(
    State(manager): State<Arc<UpstreamManager>>,
    Path(id): Path<String>,
) -> StatusCode {
    if manager.toggle_node(&id).await {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn set_agent_node(
    State(manager): State<Arc<UpstreamManager>>,
    Path(id): Path<String>,
) -> StatusCode {
    let current = manager.get_agent_node().await;
    let new_id = if current.as_ref().map_or(false, |n| n.id == id) { None } else { Some(id) };
    manager.set_agent_node(new_id).await;
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct UpdateWeightRequest {
    weight: usize,
}

async fn update_weight(
    State(manager): State<Arc<UpstreamManager>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateWeightRequest>,
) -> StatusCode {
    if manager.set_weight(&id, req.weight).await {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn get_stats(
    State(manager): State<Arc<UpstreamManager>>,
) -> Result<Json<StatsSummary>, StatusCode> {
    let nodes = manager.list_nodes().await;
    let agent_node_id = manager.get_agent_node().await.map(|n| n.id);

    let mut total_success = 0u64;
    let mut total_failure = 0u64;
    let mut total_active = 0u64;

    let node_resps: Vec<NodeResponse> = nodes
        .iter()
        .map(|n| {
            total_success += n.1.success_count;
            total_failure += n.1.failure_count;
            total_active += n.1.active_requests;
            n.into()
        })
        .collect();

    Ok(Json(StatsSummary {
        total_nodes: node_resps.len(),
        total_success,
        total_failure,
        total_active,
        agent_node_id,
        nodes: node_resps,
    }))
}

async fn admin_html() -> Html<&'static str> {
    Html(ADMIN_DASHBOARD_HTML)
}

pub fn create_admin_router(upstream_manager: Arc<UpstreamManager>) -> Router {
    Router::new()
        .route("/admin", get(admin_html))
        .route("/admin/upstreams", get(list_upstreams).post(add_upstream))
        .route("/admin/upstreams/{id}", delete(remove_upstream))
        .route("/admin/upstreams/{id}/toggle", post(toggle_upstream))
        .route("/admin/upstreams/{id}/set-agent", post(set_agent_node))
        .route("/admin/upstreams/{id}/weight", post(update_weight))
        .route("/admin/stats", get(get_stats))
        .with_state(upstream_manager)
}

const ADMIN_DASHBOARD_HTML: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>LLM Way 管理台</title>
<style>
* { box-sizing: border-box; margin: 0; padding: 0; }
:root {
  --bg: #eef2f6;
  --panel: #ffffff;
  --panel-soft: #f8fafc;
  --ink: #111827;
  --muted: #64748b;
  --line: #dbe3ec;
  --line-soft: #edf1f6;
  --nav: #111827;
  --nav-2: #172033;
  --cyan: #0891b2;
  --cyan-soft: #e0f7fb;
  --green: #059669;
  --green-soft: #dcfce7;
  --amber: #b45309;
  --amber-soft: #fef3c7;
  --red: #dc2626;
  --red-soft: #fee2e2;
  --shadow: 0 12px 32px rgba(15, 23, 42, 0.08);
}
body {
  font-family: Inter, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  background: var(--bg);
  color: var(--ink);
  min-height: 100vh;
}
button, input { font: inherit; }
.shell {
  display: grid;
  grid-template-columns: 232px minmax(0, 1fr);
  min-height: 100vh;
}
.sidebar {
  background: linear-gradient(180deg, var(--nav), var(--nav-2));
  color: #f8fafc;
  padding: 22px 16px;
  display: flex;
  flex-direction: column;
  gap: 26px;
}
.brand {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 0 4px 12px;
  border-bottom: 1px solid rgba(255,255,255,0.08);
}
.brand-mark {
  width: 34px;
  height: 34px;
  border-radius: 8px;
  display: grid;
  place-items: center;
  background: #e6fbff;
  color: #0f172a;
  font-weight: 800;
}
.brand-name { font-size: 16px; font-weight: 750; line-height: 1.1; }
.brand-sub { color: #94a3b8; font-size: 12px; margin-top: 3px; }
.nav { display: grid; gap: 4px; }
.nav-item {
  color: #cbd5e1;
  padding: 9px 10px;
  border-radius: 7px;
  font-size: 13px;
  display: flex;
  align-items: center;
  gap: 9px;
}
.nav-item::before {
  content: "";
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: #475569;
}
.nav-item.active {
  color: #ffffff;
  background: rgba(255,255,255,0.08);
}
.nav-item.active::before { background: #22d3ee; }
.sidebar-footer {
  margin-top: auto;
  padding: 12px;
  border: 1px solid rgba(255,255,255,0.08);
  border-radius: 8px;
  background: rgba(255,255,255,0.04);
}
.sidebar-footer .label { color: #94a3b8; font-size: 11px; text-transform: uppercase; }
.sidebar-footer .value { margin-top: 6px; font-size: 13px; font-weight: 650; }
.main { min-width: 0; padding: 22px; }
.topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  margin-bottom: 18px;
}
.eyebrow {
  color: var(--cyan);
  font-size: 12px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
}
h1 {
  font-size: 24px;
  line-height: 1.2;
  margin-top: 4px;
  letter-spacing: 0;
}
.top-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  color: var(--muted);
  font-size: 12px;
}
.live-pill {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 32px;
  padding: 0 11px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: var(--panel);
}
.live-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  background: var(--green);
  box-shadow: 0 0 0 4px var(--green-soft);
}
.stats {
  display: grid;
  grid-template-columns: repeat(4, minmax(140px, 1fr));
  gap: 10px;
  margin-bottom: 14px;
}
.stat-card {
  background: var(--panel);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 14px 15px;
  box-shadow: 0 1px 0 rgba(15, 23, 42, 0.03);
}
.stat-card .label {
  color: var(--muted);
  font-size: 12px;
  font-weight: 650;
}
.stat-card .value {
  font-size: 26px;
  font-weight: 760;
  margin-top: 5px;
  letter-spacing: 0;
}
.stat-card.success .value { color: var(--green); }
.stat-card.failure .value { color: var(--red); }
.stat-card.active .value { color: var(--cyan); }
.workspace {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 14px;
  align-items: start;
}
.stack { display: grid; gap: 14px; min-width: 0; }
.card {
  background: var(--panel);
  border: 1px solid var(--line);
  border-radius: 8px;
  box-shadow: var(--shadow);
  min-width: 0;
}
.card-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 16px 18px;
  border-bottom: 1px solid var(--line-soft);
}
.card h2 { font-size: 15px; font-weight: 760; }
.card-note { color: var(--muted); font-size: 12px; }
.form-row {
  display: grid;
  grid-template-columns: minmax(240px, 1.4fr) minmax(190px, 1fr) 92px auto;
  gap: 10px;
  align-items: end;
  padding: 16px 18px 18px;
}
.form-group label {
  display: block;
  font-size: 12px;
  color: var(--muted);
  font-weight: 650;
  margin-bottom: 6px;
}
.form-group input,
.wt-input {
  width: 100%;
  height: 36px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: 7px;
  color: var(--ink);
  background: #ffffff;
  font-size: 13px;
}
.form-group input:focus,
.wt-input:focus {
  outline: none;
  border-color: var(--cyan);
  box-shadow: 0 0 0 3px var(--cyan-soft);
}
.btn {
  height: 36px;
  padding: 0 13px;
  border: 1px solid transparent;
  border-radius: 7px;
  font-size: 13px;
  font-weight: 700;
  cursor: pointer;
  transition: transform 0.15s, box-shadow 0.15s, background 0.15s;
}
.btn:hover { transform: translateY(-1px); }
.btn-primary { background: #0f172a; color: #fff; box-shadow: 0 8px 18px rgba(15, 23, 42, 0.18); }
.btn-danger { background: var(--red-soft); color: var(--red); border-color: #fecaca; }
.btn-success { background: var(--green-soft); color: var(--green); border-color: #bbf7d0; }
.btn-secondary { background: var(--panel-soft); color: #334155; border-color: var(--line); }
.btn-agent { background: var(--cyan-soft); color: #0e7490; border-color: #a5f3fc; }
.btn-sm { height: 30px; padding: 0 9px; font-size: 12px; }
.table-wrap {
  max-width: 100%;
  overflow-x: auto;
}
table {
  width: 100%;
  min-width: 0;
  table-layout: fixed;
  border-collapse: collapse;
  font-size: 13px;
}
th, td {
  text-align: left;
  padding: 10px 12px;
  border-bottom: 1px solid var(--line-soft);
  vertical-align: middle;
}
th {
  background: var(--panel-soft);
  color: var(--muted);
  font-weight: 760;
  font-size: 11px;
  text-transform: uppercase;
}
tbody tr:hover { background: #fbfdff; }
.node-main { display: grid; gap: 3px; min-width: 0; }
.node-url { font-weight: 720; color: #0f172a; overflow-wrap: anywhere; }
.node-id {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 11px;
  color: var(--muted);
}
.node-meta { font-size: 11px; color: var(--muted); }
.metric { color: #334155; font-weight: 650; }
.metric-sub { display: block; color: var(--muted); font-size: 11px; margin-top: 2px; }
.wt-input { width: 58px; text-align: center; }
.stats-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(62px, 1fr));
  gap: 6px;
}
.stat-pill {
  min-width: 0;
  border: 1px solid var(--line-soft);
  border-radius: 7px;
  padding: 5px 7px;
  background: var(--panel-soft);
}
.stat-pill .k {
  display: block;
  color: var(--muted);
  font-size: 10px;
  line-height: 1.1;
  white-space: nowrap;
}
.stat-pill .v {
  display: block;
  color: #0f172a;
  font-size: 13px;
  line-height: 1.2;
  font-weight: 760;
  margin-top: 3px;
  white-space: nowrap;
}
.stat-pill.good .v { color: var(--green); }
.stat-pill.bad .v { color: var(--red); }
.stat-pill.warn .v { color: var(--amber); }
.stat-pill.info .v { color: var(--cyan); }
.badge {
  display: inline-flex;
  align-items: center;
  height: 24px;
  padding: 0 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 760;
}
.badge-enabled { background: var(--green-soft); color: var(--green); }
.badge-disabled { background: var(--red-soft); color: var(--red); }
.badge-cooldown { background: var(--amber-soft); color: var(--amber); }
.actions {
  white-space: normal;
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  align-items: center;
  min-width: 122px;
}
.empty { text-align: center; padding: 42px; color: var(--muted); font-size: 14px; }
.side-panel { display: grid; gap: 14px; }
.agent-card { padding: 16px; }
.agent-title {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  margin-bottom: 14px;
}
.agent-title h2 { font-size: 15px; }
.agent-pulse {
  color: var(--cyan);
  background: var(--cyan-soft);
  border-radius: 999px;
  padding: 4px 8px;
  font-size: 11px;
  font-weight: 760;
}
.agent-kv {
  display: grid;
  grid-template-columns: 88px minmax(0, 1fr);
  gap: 8px;
  padding: 10px 0;
  border-top: 1px solid var(--line-soft);
  font-size: 12px;
}
.agent-kv .k { color: var(--muted); }
.agent-kv .v { font-weight: 700; overflow-wrap: anywhere; }
.suggestions { display: grid; gap: 8px; margin-top: 12px; }
.suggestion {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 44px;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}
.suggestion-track {
  height: 7px;
  border-radius: 999px;
  background: #e2e8f0;
  overflow: hidden;
}
.suggestion-fill { height: 100%; border-radius: inherit; background: var(--cyan); }
.col-node { width: 32%; }
.col-stats { width: 38%; }
.col-weight { width: 8%; }
.col-status { width: 8%; }
.col-actions { width: 14%; }
.toast {
  position: fixed;
  top: 20px;
  right: 20px;
  padding: 11px 15px;
  border-radius: 8px;
  color: #fff;
  font-size: 13px;
  font-weight: 700;
  z-index: 1000;
  opacity: 0;
  transform: translateY(-6px);
  transition: opacity 0.2s, transform 0.2s;
  box-shadow: var(--shadow);
}
.toast.show { opacity: 1; transform: translateY(0); }
.toast.ok { background: var(--green); }
.toast.err { background: var(--red); }
@media (max-width: 980px) {
  .shell { grid-template-columns: 1fr; }
  .sidebar { display: none; }
  .main { padding: 16px; }
  .workspace { grid-template-columns: 1fr; }
  .stats { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .form-row { grid-template-columns: 1fr; }
  .topbar { align-items: flex-start; flex-direction: column; }
}
</style>
</head>
<body>
<div class="shell">
  <aside class="sidebar">
    <div class="brand">
      <div class="brand-mark">LW</div>
      <div>
        <div class="brand-name">LLM Way</div>
        <div class="brand-sub">Model Gateway</div>
      </div>
    </div>
    <nav class="nav" aria-label="main">
      <div class="nav-item active">Overview</div>
      <div class="nav-item">Upstreams</div>
      <div class="nav-item">Routing</div>
      <div class="nav-item">Agent Tuning</div>
      <div class="nav-item">Logs</div>
    </nav>
    <div class="sidebar-footer">
      <div class="label">Proxy endpoint</div>
      <div class="value">0.0.0.0:29696</div>
    </div>
  </aside>

  <main class="main">
    <div class="topbar">
      <div>
        <div class="eyebrow">Protocol-transparent LLM gateway</div>
        <h1>网关控制台</h1>
      </div>
      <div class="top-actions">
        <span class="live-pill"><span class="live-dot"></span>Live refresh 3s</span>
        <span class="live-pill">Admin 127.0.0.1:29697</span>
      </div>
    </div>

    <div class="stats" id="stats">
      <div class="stat-card"><div class="label">Nodes</div><div class="value" id="st-nodes">-</div></div>
      <div class="stat-card success"><div class="label">Success</div><div class="value" id="st-success">-</div></div>
      <div class="stat-card failure"><div class="label">Failures</div><div class="value" id="st-failure">-</div></div>
      <div class="stat-card active"><div class="label">Active</div><div class="value" id="st-active">-</div></div>
    </div>

    <div class="workspace">
      <section class="stack">
        <div class="card">
          <div class="card-head">
            <div>
              <h2>添加上游节点</h2>
              <div class="card-note">OpenAI-compatible base URL, key isolation, weighted routing</div>
            </div>
          </div>
          <div class="form-row">
            <div class="form-group">
              <label>Base URL</label>
              <input type="text" id="in-url" placeholder="https://api.example.com/v1">
            </div>
            <div class="form-group">
              <label>API Key</label>
              <input type="password" id="in-key" placeholder="sk-...">
            </div>
            <div class="form-group">
              <label>权重</label>
              <input type="number" id="in-weight" value="1" min="1">
            </div>
            <button class="btn btn-primary" onclick="addNode()">添加节点</button>
          </div>
        </div>

        <div class="card">
          <div class="card-head">
            <div>
              <h2>上游节点</h2>
              <div class="card-note">Latency, errors, weight and active request load</div>
            </div>
            <div class="card-note" id="table-summary">Loading</div>
          </div>
          <div class="table-wrap">
            <table id="nodes-table">
              <thead>
                <tr>
                  <th class="col-node">节点</th>
                  <th class="col-stats">运行参数</th>
                  <th class="col-weight">Weight</th>
                  <th class="col-status">Status</th>
                  <th class="col-actions">Actions</th>
                </tr>
              </thead>
              <tbody id="nodes-body">
                <tr><td colspan="5" class="empty">加载中...</td></tr>
              </tbody>
            </table>
          </div>
        </div>
      </section>

      <aside class="side-panel">
        <div class="card agent-card">
          <div class="agent-title">
            <h2>Agent Tuning</h2>
            <span class="agent-pulse">AUTO</span>
          </div>
          <div class="agent-kv">
            <div class="k">Agent node</div>
            <div class="v" id="agent-node">未选择</div>
          </div>
          <div class="agent-kv">
            <div class="k">Next run</div>
            <div class="v">Every 15s</div>
          </div>
          <div class="agent-kv">
            <div class="k">Strategy</div>
            <div class="v">Latency-aware weights</div>
          </div>
          <div class="suggestions" id="agent-suggestions">
            <div class="card-note">等待节点数据</div>
          </div>
        </div>

        <div class="card agent-card">
          <div class="agent-title">
            <h2>Routing Plane</h2>
          </div>
          <div class="agent-kv">
            <div class="k">Mode</div>
            <div class="v">Weighted least-active</div>
          </div>
          <div class="agent-kv">
            <div class="k">Failover</div>
            <div class="v">5xx / 429 retry</div>
          </div>
          <div class="agent-kv">
            <div class="k">Cooldown</div>
            <div class="v">&gt;3 consecutive failures</div>
          </div>
        </div>
      </aside>
    </div>
  </div>
</div>

<div class="toast" id="toast"></div>

<script>
const API = '';

function escapeHtml(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#039;');
}

function show(msg, ok) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.className = 'toast show ' + (ok ? 'ok' : 'err');
  setTimeout(() => t.className = 'toast', 2500);
}

async function fetchJSON(path, opts) {
  const r = await fetch(API + path, opts);
  if (!r.ok) throw new Error(r.status + ' ' + r.statusText);
  if (r.status === 204) return null;
  return r.json();
}

async function load() {
  try {
    // Save current weight input values before re-render
    const weightInputs = {};
    document.querySelectorAll('.wt-input').forEach(el => {
      weightInputs[el.dataset.nodeId] = el.value;
    });

    const data = await fetchJSON('/admin/stats');
    document.getElementById('st-nodes').textContent = data.total_nodes;
    document.getElementById('st-success').textContent = data.total_success;
    document.getElementById('st-failure').textContent = data.total_failure;
    document.getElementById('st-active').textContent = data.total_active;
    document.getElementById('table-summary').textContent = data.total_nodes + ' nodes online view';

    const agentId = data.agent_node_id;
    const agentNode = data.nodes.find(n => n.id === agentId);
    document.getElementById('agent-node').textContent = agentNode ? agentNode.base_url : '未选择';
    document.getElementById('agent-suggestions').innerHTML = data.nodes.length === 0
      ? '<div class="card-note">等待节点数据</div>'
      : data.nodes.slice(0, 4).map(n => {
          const width = Math.max(8, Math.min(100, n.weight * 10));
          return `<div class="suggestion">
            <div>
              <div class="node-id">${escapeHtml(n.id)}</div>
              <div class="suggestion-track"><div class="suggestion-fill" style="width:${width}%"></div></div>
            </div>
            <strong>${n.weight}x</strong>
          </div>`;
        }).join('');

    const tbody = document.getElementById('nodes-body');
    if (data.nodes.length === 0) {
      tbody.innerHTML = '<tr><td colspan="5" class="empty">暂无节点</td></tr>';
      return;
    }
    tbody.innerHTML = data.nodes.map(n => {
      const s = n.stats;
      const cooldown = s.consecutive_failures > 3;
      const statusCls = n.enabled ? (cooldown ? 'badge-cooldown' : 'badge-enabled') : 'badge-disabled';
      const statusText = n.enabled ? (cooldown ? '冷却中' : '启用') : '禁用';
      return `<tr>
        <td>
          <div class="node-main">
            <div class="node-url">${escapeHtml(n.base_url)}</div>
            <div class="node-id">${escapeHtml(n.id)}</div>
            <div class="node-meta">${escapeHtml(n.host)}:${n.port} / TLS ${n.use_tls ? 'on' : 'off'}</div>
          </div>
        </td>
        <td>
          <div class="stats-grid">
            <div class="stat-pill good"><span class="k">成功</span><span class="v">${s.success_count}</span></div>
            <div class="stat-pill bad"><span class="k">失败</span><span class="v">${s.failure_count}</span></div>
            <div class="stat-pill warn"><span class="k">重试</span><span class="v">${s.retry_count}</span></div>
            <div class="stat-pill info"><span class="k">活跃</span><span class="v">${s.active_requests}</span></div>
            <div class="stat-pill"><span class="k">总请求</span><span class="v">${s.total_requests}</span></div>
            <div class="stat-pill bad"><span class="k">HTTP错</span><span class="v">${s.http_error_count}</span></div>
            <div class="stat-pill warn"><span class="k">连续失败</span><span class="v">${s.consecutive_failures}</span></div>
            <div class="stat-pill"><span class="k">延迟</span><span class="v">${s.avg_latency_ms}ms</span></div>
          </div>
        </td>
        <td><input type="number" class="wt-input" data-node-id="${escapeHtml(n.id)}" value="${weightInputs[n.id] || n.weight}" min="1" onchange="setWeight('${n.id}', this.value)"></td>
        <td><span class="badge ${statusCls}">${statusText}</span></td>
        <td class="actions">
          <button class="btn btn-sm ${n.enabled ? 'btn-secondary' : 'btn-success'}" onclick="toggleNode('${n.id}')">${n.enabled ? '禁用' : '启用'}</button>
          <button class="btn btn-sm btn-danger" onclick="removeNode('${n.id}')">删除</button>
          <button class="btn btn-sm ${n.id === agentId ? 'btn-agent' : 'btn-secondary'}" onclick="setAgent('${n.id}')" title="使用此节点的凭证作为AI智能调度的Agent">${n.id === agentId ? 'Agent On' : 'Set Agent'}</button>
        </td>
      </tr>`;
    }).join('');
  } catch (e) {
    console.error(e);
    show('加载失败: ' + e.message, false);
  }
}

async function addNode() {
  const url = document.getElementById('in-url').value.trim();
  const key = document.getElementById('in-key').value.trim();
  const weight = parseInt(document.getElementById('in-weight').value) || 1;
  if (!url || !key) { show('请填写 Base URL 和 API Key', false); return; }

  try {
    await fetchJSON('/admin/upstreams', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ base_url: url, api_key: key, weight })
    });
    show('节点添加成功', true);
    document.getElementById('in-url').value = '';
    document.getElementById('in-key').value = '';
    document.getElementById('in-weight').value = '1';
    load();
  } catch (e) {
    show('添加失败: ' + e.message, false);
  }
}

async function removeNode(id) {
  if (!confirm('确定删除该节点?')) return;
  try {
    await fetchJSON('/admin/upstreams/' + id, { method: 'DELETE' });
    show('节点已删除', true);
    load();
  } catch (e) {
    show('删除失败: ' + e.message, false);
  }
}

async function toggleNode(id) {
  try {
    await fetchJSON('/admin/upstreams/' + id + '/toggle', { method: 'POST' });
    show('状态已切换', true);
    load();
  } catch (e) {
    show('切换失败: ' + e.message, false);
  }
}

async function setAgent(id) {
  try {
    await fetchJSON('/admin/upstreams/' + id + '/set-agent', { method: 'POST' });
    show('Agent 节点已更新', true);
    load();
  } catch (e) {
    show('设置失败: ' + e.message, false);
  }
}

async function setWeight(id, val) {
  const weight = parseInt(val);
  if (!weight || weight < 1) { show('权重必须 >= 1', false); return; }
  try {
    await fetchJSON('/admin/upstreams/' + id + '/weight', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ weight })
    });
    show('权重已更新为 ' + weight, true);
    load();
  } catch (e) {
    show('更新失败: ' + e.message, false);
  }
}

load();
setInterval(load, 3000);
</script>
</body>
</html>"##;
