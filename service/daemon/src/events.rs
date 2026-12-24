use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;
use wayrill_protocol::{Message, API_VERSION};

const REPLAY_CAPACITY: usize = 256;

#[derive(Clone)]
pub enum Delivery {
    Event(Arc<Message>),
    Snapshot(u64),
}
type Subscription = (
    Option<Published>,
    u64,
    bool,
    Vec<Arc<Message>>,
    broadcast::Receiver<Delivery>,
);

#[derive(Default)]
struct State {
    sequence: u64,
    evicted_through: u64,
    replay: VecDeque<(u64, Arc<Message>)>,
    latest: Option<(u64, Arc<Message>)>,
    profile: Option<Arc<Value>>,
}

pub struct Published {
    message: Arc<Message>,
    pub profile: Arc<Value>,
    pub sequence: u64,
}
impl Published {
    pub fn snapshot(&self) -> &Value {
        match self.message.as_ref() {
            Message::Event { payload, .. } => payload,
            _ => unreachable!(),
        }
    }
}
impl State {
    fn published(&self) -> Option<Published> {
        Some(Published {
            message: self.latest.as_ref()?.1.clone(),
            profile: self.profile.as_ref()?.clone(),
            sequence: self.sequence,
        })
    }
}

pub struct Events {
    pub instance_id: String,
    pub routing: crate::routing_log::Log,
    pub receipts: crate::operation_receipts::Receipts,
    pub runtime_exit: tokio::sync::Notify,
    state: Mutex<State>,
    activity: Mutex<(Value, Value, std::time::Instant)>,
    tx: broadcast::Sender<Delivery>,
}
impl Events {
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(REPLAY_CAPACITY);
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Arc::new(Self {
            instance_id: format!("{}-{}", std::process::id(), started_at.as_nanos()),
            routing: crate::routing_log::Log::default(),
            receipts: crate::operation_receipts::Receipts::default(),
            runtime_exit: tokio::sync::Notify::new(),
            state: Mutex::new(State::default()),
            activity: Mutex::new((Value::Null, Value::Null, std::time::Instant::now())),
            tx,
        })
    }
    /// Available without the kernel lock, including during slow native work.
    pub fn activity(&self) -> Value {
        let activity = self.activity.lock().unwrap();
        serde_json::json!({"instanceId":self.instance_id,"lifecycle":activity.0,"nativeActivity":activity.1,"idleMs":wayrill_diagnostics::millis(activity.2.elapsed())})
    }
    pub fn publish(&self, kind: &str, payload: Value) {
        self.record(kind, payload, None);
    }
    pub fn publish_runtime(&self, kind: &str, payload: Value, profile: impl FnOnce() -> Value) {
        let replace = {
            let state = self.state.lock().unwrap();
            state
                .profile
                .as_ref()
                .is_none_or(|view| view["revision"] != payload["config"]["revision"])
        };
        self.record(kind, payload, Some(replace.then(profile)));
    }
    fn record(&self, kind: &str, payload: Value, runtime: Option<Option<Value>>) {
        crate::diagnostics::event(kind, &payload);
        // Both publishers queue delivery under the sequence lock so subscribers
        // cannot receive a newer snapshot before an earlier event.
        let mut state = self.state.lock().unwrap();
        if kind == "runtime.activity"
            || (payload.get("core").is_some() && payload.get("lifecycle").is_some())
        {
            let mut activity = self.activity.lock().unwrap();
            if kind == "runtime.activity" {
                activity.1 = payload.clone();
            } else {
                activity.0 = payload["lifecycle"].clone();
                activity.1 = Value::Null;
            }
            activity.2 = std::time::Instant::now();
        }
        state.sequence += 1;
        let sequence = state.sequence;
        let message = self.message(sequence, kind, payload);
        if let Some(profile) = runtime {
            if let Some(profile) = profile {
                state.profile = Some(Arc::new(profile));
            }
            state.latest = Some((sequence, message.clone()));
        }
        state.replay.push_back((sequence, message.clone()));
        if state.replay.len() > REPLAY_CAPACITY {
            state.evicted_through = state.replay.pop_front().unwrap().0;
        }
        let _ = self.tx.send(Delivery::Event(message));
    }

    pub fn published(&self) -> Option<Published> {
        self.state.lock().unwrap().published()
    }

    pub fn publish_snapshot(&self, payload: Value) {
        let mut state = self.state.lock().unwrap();
        state.sequence += 1;
        let sequence = state.sequence;
        state.latest = Some((
            sequence,
            self.message(sequence, "service.snapshot", payload),
        ));
        // A slot preserves wire order without keeping an obsolete payload alive.
        let _ = self.tx.send(Delivery::Snapshot(sequence));
    }

    pub fn resolve(&self, delivery: Delivery) -> Option<Arc<Message>> {
        match delivery {
            Delivery::Event(message) => Some(message),
            Delivery::Snapshot(sequence) => self
                .state
                .lock()
                .unwrap()
                .latest
                .as_ref()
                .filter(|(latest, _)| *latest == sequence)
                .map(|(_, message)| message.clone()),
        }
    }

    fn message(&self, sequence: u64, kind: &str, payload: Value) -> Arc<Message> {
        Arc::new(Message::Event {
            api_version: API_VERSION,
            instance_id: self.instance_id.clone(),
            sequence,
            timestamp_ms: wayrill_diagnostics::timestamp_ms(),
            kind: kind.into(),
            payload,
        })
    }
    pub fn sequence(&self) -> u64 {
        self.state.lock().unwrap().sequence
    }
    pub fn subscribe(&self, after: u64, instance: Option<&str>) -> Subscription {
        let state = self.state.lock().unwrap();
        let restarted = instance.is_some_and(|id| id != self.instance_id);
        let after = if restarted { 0 } else { after };
        let gap = restarted || after > state.sequence || after < state.evicted_through;
        let replay = state
            .replay
            .iter()
            .filter(|(sequence, _)| *sequence > after)
            .map(|(_, message)| message.clone())
            .collect();
        (
            state.published(),
            state.sequence,
            gap,
            replay,
            self.tx.subscribe(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn reads_and_subscriptions_see_lifecycle_progress_without_waiting_for_telemetry() {
        let events = Events::new();
        let sample =
            |revision, phase| json!({"config":{"revision":revision},"core":{},"lifecycle":phase});
        events.publish_runtime(
            "service.ready",
            sample(1, "running"),
            || json!({"revision":1}),
        );
        events.publish_snapshot(sample(1, "running"));
        events.publish_runtime(
            "runtime.progress",
            sample(1, "stopping"),
            || json!({"revision":1}),
        );
        let (view, sequence, _, _, _) = events.subscribe(0, None);
        let view = view.unwrap();
        assert_eq!(
            events.published().unwrap().snapshot()["lifecycle"],
            "stopping"
        );
        assert_eq!(view.snapshot()["lifecycle"], "stopping");
        assert_eq!(
            view.profile["revision"],
            view.snapshot()["config"]["revision"]
        );
        assert_eq!(view.sequence, sequence);
        events.publish_runtime(
            "config.changed",
            sample(2, "running"),
            || json!({"revision":2}),
        );
        assert_eq!(events.published().unwrap().profile["revision"], 2);
    }
    #[test]
    fn native_progress_query_is_independent_of_kernel_and_cleared_by_stage_changes() {
        let events = Events::new();
        events.publish(
            "runtime.progress",
            json!({"core":{},"lifecycle":{"operation":"start"}}),
        );
        events.publish(
            "runtime.activity",
            json!({"phase":"enablePublic","elapsedMs":31000}),
        );
        let view = events.activity();
        assert_eq!(view["nativeActivity"]["elapsedMs"], 31000);
        assert_eq!(view["lifecycle"]["operation"], "start");
        events.publish("core.log", json!({"text":"unrelated"}));
        assert_eq!(events.activity()["nativeActivity"], view["nativeActivity"]);
        events.publish("runtime.progress", json!({"core":{},"lifecycle":null}));
        assert!(events.activity()["nativeActivity"].is_null());
        assert!(events.activity()["lifecycle"].is_null());
    }
    #[test]
    fn bounded_replay_reports_gap() {
        let e = Events::new();
        for _ in 0..300 {
            e.publish("test", json!({}));
        }
        let (_, seq, gap, events, _) = e.subscribe(1, Some(&e.instance_id));
        assert_eq!(seq, 300);
        assert!(gap);
        assert_eq!(events.len(), 256);
    }
    #[test]
    fn exact_cursor_has_no_duplicates() {
        let e = Events::new();
        e.publish("test", json!({}));
        let (_, _, gap, events, _) = e.subscribe(1, Some(&e.instance_id));
        assert!(!gap);
        assert!(events.is_empty());
    }
    #[test]
    fn new_instance_replays_even_if_old_cursor_is_lower() {
        let e = Events::new();
        for _ in 0..3 {
            e.publish("test", json!({}));
        }
        let (_, _, gap, replay, _) = e.subscribe(1, Some("previous-service-instance"));
        assert!(gap);
        assert_eq!(replay.len(), 3);
    }

    #[test]
    fn periodic_snapshots_coalesce_without_creating_a_replay_gap() {
        let e = Events::new();
        for _ in 0..300 {
            e.publish_snapshot(json!({"sample":"old"}));
        }
        let (_, _, _, _, mut live) = e.subscribe(0, None);
        e.publish_snapshot(json!({"sample":"superseded"}));
        e.publish("core.state", json!({"state":"running"}));
        e.publish_snapshot(json!({"sample":"latest"}));
        e.publish("core.log", json!({"message":"finished"}));

        assert!(e.resolve(live.try_recv().unwrap()).is_none());
        for (sequence, kind) in [
            (302, "core.state"),
            (303, "service.snapshot"),
            (304, "core.log"),
        ] {
            let message = e.resolve(live.try_recv().unwrap()).unwrap();
            assert!(matches!(message.as_ref(), Message::Event {
                sequence: actual, kind: name, ..
            } if *actual == sequence && name == kind));
        }
        let (_, sequence, gap, replay, _) = e.subscribe(1, Some(&e.instance_id));
        assert_eq!(sequence, 304);
        assert!(!gap);
        assert_eq!(replay.len(), 2);
        assert!(matches!(
            replay[0].as_ref(),
            Message::Event { sequence: 302, .. }
        ));
        assert!(matches!(
            replay[1].as_ref(),
            Message::Event { sequence: 304, .. }
        ));
    }
}
