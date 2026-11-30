//! The watch kept on every terminal recorded: whether it still runs, and
//! what the terminal host took with it, brought back or let go as the user's
//! settings say.
use std::time::Duration;

use super::Context;
use crate::delegation::Result;
use crate::restore::Fate;
use crate::settings::RestoreSessions;

/// `told`, unless the terminal host is taking down what it tells ended.
/// The listing is read before it is asked, so whatever its stop ended is
/// already ended by the time it says it drains.
async fn judged(context: &Context, told: Fate) -> Fate {
    if told != Fate::Ended {
        return told;
    }
    crate::restore::settled(told, context.daemon.draining().await.ok())
}

pub(super) async fn supervise(context: Context) {
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let watcher = Watcher;
    let mut last_error = None;
    loop {
        interval.tick().await;
        let result = watcher.tick(&context).await;
        let error = result.err().map(|error| error.to_string());
        if let Some(error) = error.as_deref().filter(|_| error != last_error) {
            tracing::warn!(%error, "cannot watch terminals");
        }
        last_error = error;
    }
}

struct Watcher;

impl Watcher {
    async fn tick(&self, context: &Context) -> Result<()> {
        let native = tokio::time::timeout(Duration::from_secs(3), context.daemon.sessions())
            .await
            .map_err(|_| crate::delegation::Error::storage("the terminal daemon did not answer"))?
            .map_err(crate::delegation::Error::storage)?;
        let now = context.daemon.generation();
        let interrupted = self.terminals(context, &native, now.as_deref()).await?;
        let restore = context
            .settings()
            .map_or(RestoreSessions::Ask, |settings| settings.restore_sessions);
        if interrupted && restore != RestoreSessions::Ask {
            let waiting = context
                .call(|store| Ok(crate::restore::listed(&store.interrupted_terminals()?)))
                .await?;
            let chosen: Vec<String> = waiting.into_iter().map(|w| w.id).collect();
            tokio::spawn(async move {
                let done = match restore {
                    RestoreSessions::Always => crate::restore::bring_back(chosen).await.map(drop),
                    _ => crate::restore::let_go(chosen).await,
                };
                if let Err(error) = done {
                    tracing::warn!(%error, "cannot settle what the terminal host took with it");
                }
            });
        }
        Ok(())
    }

    async fn terminals(
        &self,
        context: &Context,
        native: &[adroit_term::Session],
        now: Option<&str>,
    ) -> Result<bool> {
        let kept = context.call(|store| store.terminals()).await?;
        let mut interrupted = false;
        for kept in kept {
            let id = kept.terminal.id;
            let listed = native.iter().find(|n| n.id == id).map(|n| n.exited);
            let told = crate::restore::fate(listed, kept.generation.as_deref(), now);
            match judged(context, told).await {
                Fate::Interrupted => {
                    context
                        .call(move |store| store.interrupt_terminal(id))
                        .await?;
                    interrupted = true;
                }
                Fate::Ended => context.call(move |store| store.end_terminal(id)).await?,
                Fate::Runs | Fate::Unknown => {}
            }
        }
        Ok(interrupted)
    }
}
