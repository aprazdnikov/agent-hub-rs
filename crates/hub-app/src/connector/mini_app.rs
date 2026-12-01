//! The mobile panel follows the live settings independently of Telegram polling.
use hub_core::{
    domain::AbsolutePath,
    settings::{Settings, TelegramSettings},
};
use hub_telegram::{hub::HubMessage, mini_http::PanelLinks};
use std::{io, net::Ipv4Addr, num::NonZeroU16, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
};
use tokio_util::sync::CancellationToken;

type Binding = (NonZeroU16, PathBuf);
const BIND_RETRY: Duration = Duration::from_secs(2);

fn binding(settings: &Settings, connected: &TelegramSettings) -> Option<Binding> {
    let port = settings.mini_app_port?;
    (settings.telegram.token == connected.token && settings.telegram.chat == connected.chat)
        .then(|| (port, settings.workspace_root.clone()))
}

async fn bind(port: NonZeroU16, path: PathBuf) -> io::Result<(TcpListener, AbsolutePath)> {
    let root = tokio::task::spawn_blocking(move || hub_telegram::paths::workspace_root(&path))
        .await?
        .map_err(io::Error::other)?;
    Ok((TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).await?, root))
}

/// Start watching immediately. Await the returned future to stop and join the server.
pub(super) fn start(
    settings: watch::Receiver<Arc<Settings>>,
    connected: TelegramSettings,
    panel: watch::Sender<Option<(NonZeroU16, PanelLinks)>>,
    mailbox: mpsc::Sender<HubMessage>,
) -> impl Future<Output = ()> + Send + 'static {
    let stop = CancellationToken::new();
    let task = tokio::spawn(run(settings, connected, panel, mailbox, stop.clone()));
    let guard = stop.drop_guard();
    async move {
        drop(guard);
        let _ = task.await;
    }
}

async fn run(
    mut settings: watch::Receiver<Arc<Settings>>,
    connected: TelegramSettings,
    panel: watch::Sender<Option<(NonZeroU16, PanelLinks)>>,
    mailbox: mpsc::Sender<HubMessage>,
    stop: CancellationToken,
) {
    loop {
        let wanted = binding(&settings.borrow_and_update(), &connected);
        let mut changes = settings.clone();
        let reconfigure = async {
            let _ = changes.wait_for(|s| binding(s, &connected) != wanted).await;
        };
        tokio::pin!(reconfigure);
        let listener = async {
            let Some((port, path)) = &wanted else {
                return std::future::pending().await;
            };
            let (socket, root) = bind(*port, path.clone()).await?;
            let links = PanelLinks::new(&connected.token, connected.chat, &root);
            panel.send_replace(Some((*port, links.clone())));
            tracing::info!(%port, "Telegram Mini App listening on loopback");
            let cancel = stop.child_token();
            let _guard = cancel.clone().drop_guard();
            hub_telegram::mini_http::serve(socket, settings.clone(), links, mailbox.clone(), cancel)
                .await
        };
        // Dropping serve must also drop its in-flight connection tasks.
        let failed = tokio::select! {
            () = stop.cancelled() => break,
            () = mailbox.closed() => break,
            () = &mut reconfigure => false,
            result = listener => {
                if let Err(error) = result {
                    tracing::warn!(%error, "Telegram Mini App unavailable");
                }
                true
            }
        };
        panel.send_replace(None);
        if failed {
            tokio::select! {
                () = stop.cancelled() => break,
                () = mailbox.closed() => break,
                () = &mut reconfigure => {},
                () = tokio::time::sleep(BIND_RETRY) => {},
            }
        }
        if settings.has_changed().is_err() {
            break;
        }
    }
    panel.send_replace(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_core::settings::Draft;

    #[tokio::test]
    async fn panel_follows_enable_root_change_and_disable_while_the_bot_is_running() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let settings = Draft {
            token: "1:local-test".into(),
            chat: "-100".into(),
            users: "1".into(),
            workspace_root: root.path().display().to_string(),
            ..Draft::default()
        }
        .parse(root.path())
        .unwrap();
        let connected = settings.telegram.clone();
        let (settings, live) = watch::channel(Arc::new(settings));
        let (panel, mut active) = watch::channel(None);
        let (mailbox, _inbox) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(live, connected, panel, mailbox, cancel.clone()));
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = NonZeroU16::new(reserve.local_addr().unwrap().port()).unwrap();
        drop(reserve);
        settings.send_modify(|s| Arc::make_mut(s).mini_app_port = Some(port));
        let first = tokio::time::timeout(Duration::from_secs(5), active.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap()
            .as_ref()
            .unwrap()
            .1
            .start_param(hub_core::domain::UserId(1));
        assert!(
            reqwest::get(format!("http://127.0.0.1:{port}/")).await.unwrap().status().is_success()
        );
        settings.send_modify(|s| Arc::make_mut(s).workspace_root = other.path().to_owned());
        drop(
            tokio::time::timeout(
                Duration::from_secs(5),
                active.wait_for(|panel| {
                    panel.as_ref().is_some_and(|(_, links)| {
                        links.start_param(hub_core::domain::UserId(1)) != first
                    })
                }),
            )
            .await
            .unwrap()
            .unwrap(),
        );
        settings.send_modify(|s| Arc::make_mut(s).mini_app_port = None);
        drop(
            tokio::time::timeout(Duration::from_secs(5), active.wait_for(Option::is_none))
                .await
                .unwrap()
                .unwrap(),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
        task.await.unwrap();
    }
}
