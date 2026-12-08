use std::sync::LazyLock;
/// Set when the window was asked to close over D-Bus; the window follows it with a
/// subscription (no polling).
pub static CLOSE: LazyLock<tokio::sync::watch::Sender<bool>> =
    LazyLock::new(|| tokio::sync::watch::channel(false).0);
struct Window;
#[zbus::interface(name = "io.github.ubruckhaus.LlmMonitor.Window")]
impl Window {
    fn close(&self) {
        CLOSE.send_replace(true);
    }
}
/// Tells the open window to close (a second `--window` start toggles, as the tray does).
pub async fn close_running() {
    if let Ok(connection) = zbus::Connection::session().await {
        let _ = connection
            .call_method(Some("io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Window"), "/Window", Some("io.github.ubruckhaus.LlmMonitor.Window"), "Close", &())
            .await;
    }
}

pub async fn claim() -> zbus::Result<Option<zbus::Connection>> {
    let connection = zbus::connection::Builder::session()?
        .serve_at("/Window", Window)?
        .build()
        .await?;
    match connection
        .request_name_with_flags(
            "io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Window",
            zbus::fdo::RequestNameFlags::DoNotQueue.into(),
        )
        .await
    {
        Ok(_) => Ok(Some(connection)),
        Err(zbus::Error::NameTaken) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn close_wakes_a_subscriber_without_polling() {
        let mut rx = CLOSE.subscribe();
        rx.borrow_and_update();
        let waiter = tokio::spawn(async move {
            rx.changed().await.unwrap();
            *rx.borrow_and_update()
        });
        Window.close();
        assert!(tokio::time::timeout(std::time::Duration::from_secs(1), waiter).await.unwrap().unwrap());
        CLOSE.send_replace(false);
    }
    #[tokio::test]
    #[ignore = "run under dbus-run-session with --ignored"]
    async fn single_instance_and_close() {
        let first = claim().await.unwrap().unwrap();
        assert!(claim().await.unwrap().is_none());
        let client = zbus::Connection::session().await.unwrap();
        let proxy = zbus::Proxy::new(
            &client,
            "io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Window",
            "/Window",
            "io.github.ubruckhaus.LlmMonitor.Window",
        )
        .await
        .unwrap();
        proxy.call::<_, _, ()>("Close", &()).await.unwrap();
        assert!(*CLOSE.borrow());
        CLOSE.send_replace(false);
        drop(first);
    }
}
