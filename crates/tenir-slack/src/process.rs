// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The Slack process: it keeps the socket open, answers each mention, hands
//! each click on, and every few seconds brings the channels in step with
//! the keeper's matters.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tenir_chat::Listing;
use tokio::sync::{RwLock, mpsc};

use crate::api::Slack;
use crate::events::{Click, Event};
use crate::keeper::Keeper;
use crate::ledger::Keep;
use crate::matters::{self, Channels};
use crate::mention::Mentions;
use crate::socket::{self, Stopped};

type Clicking<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Takes a click on a button of one of Tenir's messages.
pub trait Clicks: Send + Sync {
    fn click<'a>(&'a self, click: &'a Click, listing: &'a Listing) -> Clicking<'a>;
}

/// Everything the Slack process runs on.
pub struct Process {
    pub slack: Slack,
    pub keeper: Keeper,
    pub keep: Arc<dyn Keep>,
    pub mentions: Arc<Mentions>,
    pub clicks: Option<Arc<dyn Clicks>>,
    /// What was asked for in threads lately, to follow.
    pub inbox: Arc<std::sync::Mutex<Vec<crate::ledger::Follow>>>,
    /// How often the channels are brought in step with the keeper.
    pub every: Duration,
}

impl Process {
    /// Runs until the socket stops for good, and says why.
    pub async fn run(self) -> Stopped {
        let listing = self.mentions.listing.clone();
        let (events, mut taken) = mpsc::channel::<Event>(64);
        let slack = self.slack.clone();
        let socket = tokio::spawn(async move { socket::run(&slack, events).await });
        let mut ledger = match self.keep.load().await {
            Ok(ledger) => ledger,
            Err(e) => {
                note!("{e}; starting with an empty ledger");
                Default::default()
            }
        };
        // A ledger without a card, as a new pod has, is filled from the
        // channels at the first round that reaches the keeper.
        let mut to_read_back = ledger.matters.is_empty();
        if !to_read_back {
            note!("the ledger holds {} cards", ledger.matters.len());
        }
        let mut tick = tokio::time::interval(self.every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    self.round(&listing, &mut ledger, &mut to_read_back).await;
                }
                event = taken.recv() => {
                    let Some(event) = event else { break };
                    self.dispatch(event, &listing);
                }
            }
        }
        socket.await.unwrap_or(Stopped::Unheard)
    }

    /// One round: the keeper's listing, drawn in every channel it names.
    /// The first one with `to_read_back` first finds the cards already
    /// posted.
    async fn round(
        &self,
        listing: &Arc<RwLock<Listing>>,
        ledger: &mut crate::ledger::Ledger,
        to_read_back: &mut bool,
    ) {
        let fresh = match self.keeper.listing().await {
            Ok(fresh) => fresh,
            Err(e) => {
                note!("{e}");
                return;
            }
        };
        {
            let before = listing.read().await;
            if before.channels != fresh.channels || before.act_for_people != fresh.act_for_people {
                note!(
                    "the charter names {} channel(s) for cluster {}: {}; people act in their own name: {}",
                    fresh.channels.len(),
                    fresh.cluster,
                    fresh.channels.join(", "),
                    if fresh.act_for_people { "yes" } else { "no" }
                );
            }
        }
        let before = ledger.clone();
        // The workloads' states are read only when an unmet matter that the
        // keeper no longer lists waits to be ended as the keeper has it.
        let unlisted_unmet = ledger.matters.values().any(|e| {
            e.matter.kind == tenir_chat::MatterKind::Unmet
                && e.ended_at.is_none()
                && !e.gone
                && !fresh.matters.iter().any(|m| m.key == e.matter.key)
        });
        let states = if unlisted_unmet {
            match self.keeper.workloads().await {
                Ok(states) => Some(states),
                Err(e) => {
                    note!("the workloads' states: {e}");
                    None
                }
            }
        } else {
            None
        };
        let to = Channels {
            slack: &self.slack,
            channels: &fresh.channels,
            act: fresh.act_for_people,
            states: states.as_deref(),
        };
        if std::mem::take(to_read_back) {
            let (found, troubles) = matters::read_back(
                &to,
                &self.mentions.me,
                &fresh.matters,
                ledger,
                jiff::Timestamp::now(),
            )
            .await;
            note!("no ledger yet: found {found} cards of open or recent matters in the channels");
            for trouble in troubles {
                note!("channel {}: {}", trouble.channel, trouble.why);
            }
        }
        for trouble in matters::draw(&to, &fresh.matters, ledger, jiff::Timestamp::now()).await {
            note!("channel {}: {}", trouble.channel, trouble.why);
        }
        *listing.write().await = fresh;
        crate::asks::follow_round(
            &self.slack,
            &self.keeper,
            &self.inbox,
            ledger,
            jiff::Timestamp::now(),
        )
        .await;
        if *ledger != before
            && let Err(e) = self.keep.save(ledger).await
        {
            note!("{e}");
        }
    }

    fn dispatch(&self, event: Event, listing: &Arc<RwLock<Listing>>) {
        match event {
            Event::Mention(mention) => {
                note!(
                    "a mention by {} in {}, thread {}",
                    mention.user,
                    mention.channel,
                    mention.thread_ts()
                );
                let mentions = self.mentions.clone();
                tokio::spawn(async move {
                    if let Err(e) = mentions.handle(&mention).await {
                        note!("a mention in {}: {e}", mention.channel);
                    }
                });
            }
            Event::Click(click) => {
                note!(
                    "a click on {} by {} in {}",
                    click.action,
                    click.user,
                    click.channel
                );
                let Some(clicks) = self.clicks.clone() else {
                    return;
                };
                let listing = listing.clone();
                tokio::spawn(async move {
                    let listing = listing.read().await.clone();
                    clicks.click(&click, &listing).await;
                });
            }
        }
    }
}
