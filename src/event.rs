use crate::action::Action;
use crossterm::event::{self, Event, KeyEventKind};
use tokio::sync::mpsc::Sender;

/// Reads terminal key events and sends recognized actions to the application.
pub fn listen(action_tx: Sender<Action>) -> color_eyre::Result<()> {
    forward_input(action_tx, || {
        if !event::poll(std::time::Duration::from_millis(100))? {
            return Ok(None);
        }
        Ok(match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(Action::Key(key)),
            Event::Resize(_, _) => Some(Action::Resize),
            _ => None,
        })
    })
}

fn forward_input(
    tx: Sender<Action>,
    mut read: impl FnMut() -> std::io::Result<Option<Action>>,
) -> color_eyre::Result<()> {
    while !tx.is_closed() {
        if let Some(action) = read()?
            && tx.blocking_send(action).is_err()
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn closing_a_full_channel_stops_burst_input_cleanly() {
        let (tx, mut rx) = mpsc::channel(8);
        let (full, ready) = tokio::sync::oneshot::channel();
        let listener = tokio::task::spawn_blocking(move || {
            let mut full = Some(full);
            let mut count = 0;
            forward_input(tx, || {
                count += 1;
                if count == 10 {
                    full.take().unwrap().send(()).unwrap();
                }
                Ok(Some(Action::Quit))
            })
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            assert!(matches!(rx.recv().await, Some(Action::Quit)));
            ready.await.unwrap();
            assert_eq!(rx.capacity(), 0);
            drop(rx);
            listener.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }
}
