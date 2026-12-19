use glasshouse::{
    config::Config,
    display::{PatternSource, ScreenDisplay},
    server::{Platform, SessionBackends},
    state::{Control, UiEvent, UiSink},
};
use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler};
use std::net::SocketAddr;
use std::{sync::Arc, time::Duration};
struct Mock;
impl RdpServerInputHandler for Mock {
    fn keyboard(&mut self, e: KeyboardEvent) {
        println!("KEY {e:?}");
    }
    fn mouse(&mut self, e: MouseEvent) {
        println!("MOUSE {e:?}");
    }
}
impl UiSink for Mock {
    fn event(&self, ev: UiEvent) {
        println!("EVENT {ev:?}");
    }
}
fn main() -> anyhow::Result<()> {
    let addr: SocketAddr = format!("127.0.0.1:{}", std::env::args().nth(1).unwrap()).parse()?;
    let dir = tempfile::tempdir()?;
    unsafe { std::env::set_var("GLASSHOUSE_CONFIG_DIR", dir.path()) };
    let fp = glasshouse::tls::generate(Some(addr.ip()))?;
    println!("FINGERPRINT {}", fp.0);
    let cfg = Config {
        username: "rdptest".into(),
        password_hash: glasshouse::auth::hash_password(&std::env::var(
            "GLASSHOUSE_SYNTHETIC_PASS",
        )?)?,
        clipboard: false,
        file_transfer: false,
        audio: false,
        ..Default::default()
    };
    let platform = Platform {
        make_session: Box::new(|| {
            Ok(SessionBackends {
                display: Box::new(ScreenDisplay::new(
                    Box::new(|| Ok(Box::new(PatternSource::new(1280, 720, true)))),
                    20,
                )),
                input: Box::new(Mock),
                cliprdr: None,
                sound: None,
            })
        }),
        release_input: Box::new(|| {}),
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let ctl = Control::new();
        let stop = ctl.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(45)).await;
            stop.stop_server()
        });
        let stop = ctl.clone();
        std::thread::spawn(move || {
            let mut msg = String::new();
            let _ = std::io::stdin().read_line(&mut msg);
            stop.stop_server()
        });
        glasshouse::server::run(cfg, addr, Arc::new(Mock), ctl, platform).await
    })
}
