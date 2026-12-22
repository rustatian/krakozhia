use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::{ActiveTheme as _, Root, ThemeMode};
use krakozhia_desktop::api::{ConnectionConfig, ConnectionState, GrpcClient};
use krakozhia_desktop::pb::ops_service_server::{OpsService, OpsServiceServer};
use krakozhia_desktop::pb::workspace_service_server::{WorkspaceService, WorkspaceServiceServer};
use krakozhia_desktop::pb::{
    GetMetaRequest, GetMetaResponse, StoreStats, WatchWorkspaceRequest, WatchWorkspaceResponse,
    WorkspaceHealth, WorkspaceSnapshot, watch_workspace_response,
};
use krakozhia_desktop::state::{AppRoute, DesktopSettings};
use krakozhia_desktop::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use krakozhia_desktop::ui::{AppShell, CycleTheme, bind_keys};
use tokio::sync::watch;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

const VALID_TOKEN: &str = "krakozhia-test-bearer-token";

fn require_bearer<T>(req: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {VALID_TOKEN}");
    match req
        .metadata()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(Status::unauthenticated("missing or invalid bearer token")),
    }
}

struct MockOpsService;

#[tonic::async_trait]
impl OpsService for MockOpsService {
    async fn get_meta(
        &self,
        request: Request<GetMetaRequest>,
    ) -> Result<Response<GetMetaResponse>, Status> {
        require_bearer(&request)?;
        Ok(Response::new(GetMetaResponse {
            version: "0.9.0-test".to_string(),
            public_url: "https://kb.lab.rustatian.me".to_string(),
            temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
            temporal_enabled: true,
            database_status: "ok".to_string(),
            stats: Some(StoreStats { reviews: 3 }),
        }))
    }
}

struct MockWorkspaceService {
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl WorkspaceService for MockWorkspaceService {
    async fn watch_workspace(
        &self,
        request: Request<WatchWorkspaceRequest>,
    ) -> Result<Response<BoxStream<WatchWorkspaceResponse>>, Status> {
        require_bearer(&request)?;
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(WatchWorkspaceResponse {
                    payload: Some(watch_workspace_response::Payload::Snapshot(
                        WorkspaceSnapshot {
                            seq: 1,
                            health: Some(WorkspaceHealth {
                                version: "0.9.0-test".to_string(),
                                database_status: "ok".to_string(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                }))
                .await;
            tokio::select! {
                _ = tx.closed() => {}
                _ = shutdown.wait_for(|&stopped| stopped) => {}
            }
        });
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockGrpcServer {
    grpc_url: String,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockGrpcServer {
    fn start() -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mock server runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind loopback port");
                let addr = listener.local_addr().expect("mock server local_addr");
                addr_tx.send(addr).expect("send mock server addr");

                let ops_svc = OpsServiceServer::new(MockOpsService)
                    .accept_compressed(CompressionEncoding::Gzip)
                    .send_compressed(CompressionEncoding::Gzip);

                let ws_svc = WorkspaceServiceServer::new(MockWorkspaceService {
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(ws_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock grpc");
            });
        });

        let addr = addr_rx.recv().expect("receive mock server address");
        Self {
            grpc_url: format!("http://{addr}"),
            shutdown_tx,
            thread: Some(thread),
        }
    }
}

impl Drop for MockGrpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn draw_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

fn pump_until(cx: &VisualTestContext, description: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
async fn grpc_client_public_api_auth_and_meta(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let client = GrpcClient::new().expect("create GrpcClient");

    let bad_cfg = ConnectionConfig {
        grpc_url: server.grpc_url.clone(),
        token: "wrong-token".to_string(),
    };
    let bad_debug = format!("{bad_cfg:?}");
    assert!(bad_debug.contains("[REDACTED]"));
    assert!(!bad_debug.contains("wrong-token"));

    let bad_call = client.validate_connection(bad_cfg);
    let bad_err = cx
        .spawn(async move |_| bad_call.recv().await)
        .await
        .expect_err("wrong bearer token must fail");
    assert!(bad_err.is_unauthenticated());

    client
        .configure(&ConnectionConfig {
            grpc_url: server.grpc_url.clone(),
            token: VALID_TOKEN.to_string(),
        })
        .expect("configure valid client");

    let meta_call = client.get_meta();
    let meta = cx
        .spawn(async move |_| meta_call.recv().await)
        .await
        .expect("GetMeta succeeds with valid Bearer token");
    assert_eq!(meta.version, "0.9.0-test");
    assert_eq!(meta.stats.as_ref().map(|s| s.reviews), Some(3));
}

#[gpui::test]
fn shell_public_api_boot_theme_rail_and_deep_links(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = MockGrpcServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");
    let (url_tx, url_rx) = async_channel::unbounded();

    cx.update(|cx| {
        register_bundled_fonts(cx).expect("register OpenMono fonts");
        gpui_component::init(cx);
        bind_keys(cx);
        apply_theme(ThemePreference::Dark, None, cx).expect("apply OpenCode theme");
        cx.set_global(GrpcClient::new().expect("create GrpcClient global"));
    });

    let settings = DesktopSettings {
        theme: ThemePreference::Dark,
        ..DesktopSettings::default()
    };
    let captured: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let captured_ref = Rc::clone(&captured);
    let sp = settings_path.clone();
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(settings, sp, Some(url_rx), window, cx));
        *captured_ref.borrow_mut() = Some(shell.clone());
        Root::new(shell, window, cx)
    });
    let shell = captured.borrow_mut().take().expect("captured AppShell");
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&shell, |this, cx| {
        assert_eq!(this.route(), &AppRoute::Settings);
        assert_eq!(cx.theme().mode, ThemeMode::Dark);
    });

    visual_cx.update_entity(&shell, |this, cx| {
        assert!(this.connect_with_config(
            &ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: VALID_TOKEN.to_string(),
            },
            cx,
        ));
    });
    pump_until(visual_cx, "shell connected via public API", || {
        visual_cx.read_entity(&shell, |this, _| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
        })
    });

    visual_cx.dispatch_action(CycleTheme);
    visual_cx.simulate_keystrokes("[");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&shell, |this, cx| {
        assert_eq!(this.settings().theme, ThemePreference::Light);
        assert_eq!(cx.theme().mode, ThemeMode::Light);
        assert!(this.settings().rail_collapsed);
    });

    url_tx
        .send_blocking("krakozhia://reviews/rev_42".to_string())
        .expect("send review deep link");
    pump_until(visual_cx, "review deep link route", || {
        visual_cx.read_entity(&shell, |this, _| {
            this.route()
                == &AppRoute::ReviewDetail {
                    id: "rev_42".to_string(),
                }
        })
    });

    let persisted = DesktopSettings::load_from(&settings_path).expect("reload settings.json");
    assert_eq!(persisted.theme, ThemePreference::Light);
    assert!(persisted.rail_collapsed);
}
