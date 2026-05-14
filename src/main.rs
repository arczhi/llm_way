mod admin;
mod proxy;
mod upstream;

use pingora_core::server::Server;
use tracing::info;

use crate::proxy::LlmProxy;
use crate::upstream::UpstreamManager;

fn main() {
    tracing_subscriber::fmt::init();

    let config_path = std::env::var("LLM_WAY_CONFIG")
        .unwrap_or_else(|_| "nodes.json".to_string());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let upstream_manager = rt.block_on(async {
        UpstreamManager::new(&config_path).await
    });

    // Start Pingora proxy server in a dedicated thread
    let manager_for_proxy = upstream_manager.clone();
    std::thread::spawn(move || {
        let mut server = Server::new(None).unwrap();
        server.bootstrap();

        let proxy = LlmProxy {
            upstream_manager: manager_for_proxy,
        };
        let mut proxy_service = pingora_proxy::http_proxy_service(&server.configuration, proxy);
        proxy_service.add_tcp("0.0.0.0:29696");

        server.add_service(proxy_service);
        info!("LLM proxy listening on 0.0.0.0:29696");
        server.run_forever();
    });

    // Run admin API server on the main thread using tokio
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let app = admin::create_admin_router(upstream_manager);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:29697")
            .await
            .unwrap();
        info!("Admin API listening on 127.0.0.1:29697");
        axum::serve(listener, app).await.unwrap();
    });
}