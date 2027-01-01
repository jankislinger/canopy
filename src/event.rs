use crate::action::{AppEvent, TerminalInput};
use crossterm::event::{self, Event, KeyEventKind};
use tokio::sync::mpsc::Sender;

/// Reads terminal key events and forwards key presses and resizes to the application.
pub fn listen(tx: Sender<AppEvent>) -> color_eyre::Result<()> {
    forward_input(tx, || {
        if !event::poll(std::time::Duration::from_millis(100))? {
            return Ok(None);
        }
        Ok(match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(TerminalInput::Key(key)),
            Event::Resize(_, _) => Some(TerminalInput::Resize),
            _ => None,
        })
    })
}

fn forward_input(
    tx: Sender<AppEvent>,
    mut read: impl FnMut() -> std::io::Result<Option<TerminalInput>>,
) -> color_eyre::Result<()> {
    while !tx.is_closed() {
        if let Some(input) = read()?
            && tx.blocking_send(AppEvent::Input(input)).is_err()
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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
                Ok(Some(TerminalInput::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))))
            })
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            assert!(matches!(rx.recv().await, Some(AppEvent::Input(TerminalInput::Key(key))) if key.code == KeyCode::Char('q')));
            ready.await.unwrap();
            assert_eq!(rx.capacity(), 0);
            drop(rx);
            listener.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }
}
