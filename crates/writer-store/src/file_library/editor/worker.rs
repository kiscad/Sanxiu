//! One ordered channel for writes and fences. A failed lane is paused while
//! other sheets continue; its authoritative pending queue lives in the editor.
use super::{
    Action, Checkpoint, Key, Receipt, Request, Result, SaveState, Snapshot, Writer, invalid,
};
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

const IDLE: Duration = Duration::from_millis(150);
const CONTINUOUS: Duration = Duration::from_millis(500);

pub(super) enum Command {
    Edit(Arc<Request>, Instant),
    Retry(String, Vec<Arc<Request>>, usize),
    Barrier(Checkpoint),
    Ack(Vec<Key>),
    Close(u64, Sender<Result<()>>),
    #[cfg(test)]
    Pause(Sender<()>, Receiver<()>),
    #[cfg(test)]
    LoseDelivery,
}

pub(super) enum Event {
    Saved(String, Vec<Receipt>, writer_core::SheetSnapshot),
    Failed(String, SaveState, usize),
    Checkpoint(Checkpoint, std::result::Result<Snapshot, String>),
}

pub(super) fn start(writer: Writer) -> Result<(Sender<Command>, Receiver<Event>)> {
    let (commands, rx) = mpsc::channel();
    let (events, tx) = mpsc::channel();
    thread::Builder::new()
        .name("file-library-save".into())
        .spawn(move || {
            Worker {
                writer,
                blocked: BTreeSet::new(),
                events,
                pending: Vec::new(),
                deadline: None,
                acknowledgements: Vec::new(),
                #[cfg(test)]
                lose_delivery: false,
            }
            .run(rx);
        })?;
    Ok((commands, tx))
}

fn ordinary(request: &Request) -> bool {
    request.assets.is_empty()
        && matches!(&request.action, Action::Edit { tx, .. }
        if tx.mergeable && tx.edits.len() == 1 && tx.object_ops.is_empty())
}

fn adjacent(last: &Request, next: &Request) -> bool {
    let (
        Action::Edit {
            tx: a,
            created_at: x,
        },
        Action::Edit {
            tx: b,
            created_at: y,
        },
    ) = (&last.action, &next.action)
    else {
        return false;
    };
    last.key.lane == next.key.lane
        && x == y
        && last.key.number.checked_add(1) == Some(next.key.number)
        && a.base_rev.0.checked_add(1) == Some(b.base_rev.0)
        && a.selection_after == b.selection_before
}

fn expires(first: Instant, last: Instant) -> Instant {
    (first + CONTINUOUS).min(last + IDLE)
}

struct Worker {
    writer: Writer,
    blocked: BTreeSet<String>,
    events: Sender<Event>,
    pending: Vec<Arc<Request>>,
    deadline: Option<(Instant, Instant)>,
    acknowledgements: Vec<Key>,
    #[cfg(test)]
    lose_delivery: bool,
}

impl Worker {
    fn run(mut self, commands: Receiver<Command>) {
        loop {
            let command = match self.deadline {
                Some((_, deadline)) => match commands
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.flush();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                None => match commands.recv() {
                    Ok(command) => command,
                    Err(_) => break,
                },
            };
            match command {
                Command::Edit(request, time) => self.enqueue(request, time),
                Command::Retry(id, mut requests, count) => {
                    self.flush();
                    self.blocked.remove(&id);
                    // The original batch may already be durable. Replay exactly
                    // that prefix before any newly queued edits.
                    self.pending.extend(requests.drain(..count));
                    self.flush();
                    for request in requests {
                        self.enqueue(request, Instant::now());
                    }
                    self.flush();
                }
                Command::Barrier(slot) => {
                    self.flush();
                    let result = self.writer.snapshot().map_err(|e| e.to_string());
                    let _ = self.events.send(Event::Checkpoint(slot, result));
                }
                Command::Ack(keys) => {
                    self.acknowledgements.extend(keys);
                    // A failed delivery acknowledgement is retried without
                    // reapplying an already durable transaction.
                    let _ = self.acknowledge();
                }
                Command::Close(session, reply) => {
                    self.flush();
                    let result = self.acknowledge().and_then(|()| self.writer.close(session));
                    if result.is_ok() {
                        // Release our lease before the caller can reopen the library.
                        drop(self);
                        let _ = reply.send(result);
                        return;
                    }
                    let _ = reply.send(result);
                }
                #[cfg(test)]
                Command::LoseDelivery => self.lose_delivery = true,
                #[cfg(test)]
                Command::Pause(entered, resume) => {
                    let _ = entered.send(());
                    let _ = resume.recv();
                }
            }
        }
        self.flush();
        let _ = self.acknowledge();
    }

    fn acknowledge(&mut self) -> Result<()> {
        if !self.acknowledgements.is_empty() {
            self.writer.ack_many(&self.acknowledgements)?;
            self.acknowledgements.clear();
        }
        Ok(())
    }

    fn enqueue(&mut self, request: Arc<Request>, time: Instant) {
        let ordinary = ordinary(&request);
        if !ordinary
            || self.deadline.is_some_and(|(_, deadline)| time >= deadline)
            || self
                .pending
                .last()
                .is_some_and(|last| !adjacent(last, &request))
        {
            self.flush();
        }
        if self.blocked.contains(request.key.lane.as_deref().unwrap()) {
            return;
        }
        self.pending.push(request);
        if ordinary {
            let first = self.deadline.map_or(time, |(first, _)| first);
            self.deadline = Some((first, expires(first, time)));
        } else {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.deadline = None;
        if self.pending.is_empty() {
            return;
        }
        let requests: Vec<_> = self.pending.drain(..).map(|r| (*r).clone()).collect();
        let id = requests[0].key.lane.as_ref().unwrap().clone();
        let result = self.writer.commit(&requests).and_then(|receipts| {
            if receipts.len() != requests.len()
                || !receipts.iter().zip(&requests).all(|(receipt, request)| {
                    let Action::Edit { tx, .. } = &request.action else {
                        return false;
                    };
                    receipt.key == request.key
                        && receipt.revisions.get(&id).copied() == tx.base_rev.0.checked_add(1)
                })
            {
                return Err(invalid("wrong save receipt"));
            }
            #[cfg(test)]
            if std::mem::take(&mut self.lose_delivery) {
                return Err(invalid("simulated lost delivery after commit"));
            }
            let saved = self.writer.snapshot()?.load(&id)?;
            if receipts.last().unwrap().revisions[&id] != saved.rev.0 {
                return Err(invalid("saved sheet replaced before delivery"));
            }
            Ok(Event::Saved(id.clone(), receipts, saved))
        });
        let event = result.unwrap_or_else(|e| {
            self.blocked.insert(id.clone());
            let issue = if self.writer.frozen() {
                SaveState::NeedsCheck(e.to_string())
            } else {
                SaveState::Failed(e.to_string())
            };
            Event::Failed(id, issue, requests.len())
        });
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactivity_and_continuous_input_have_distinct_deadlines() {
        let first = Instant::now();
        assert_eq!(expires(first, first), first + Duration::from_millis(150));
        assert_eq!(
            expires(first, first + Duration::from_millis(120)),
            first + Duration::from_millis(270)
        );
        assert_eq!(
            expires(first, first + Duration::from_millis(470)),
            first + Duration::from_millis(500)
        );
    }
}
