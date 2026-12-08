// SPDX-License-Identifier: GPL-3.0-only
use crate::{Error, Result};
use std::sync::Mutex;
const CAPACITY: usize = 32768;
const BYTE_CAPACITY: usize = 16 * 1024 * 1024;
struct State<T> {
    items: Vec<T>,
    bytes: usize,
    failure: Option<Error>,
    overflowed: bool,
}
#[derive(Debug)]
pub struct EventBatch<T> {
    pub items: Vec<T>,
    pub discontinuity: bool,
}
/// Process-event loss requests a new native snapshot. Health and flush
/// callbacks run outside the ingress lock.
pub struct EventQueue<T> {
    state: Mutex<State<T>>,
}

impl<T> Default for EventQueue<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                items: Vec::new(),
                bytes: 0,
                failure: None,
                overflowed: false,
            }),
        }
    }
}

impl<T> EventQueue<T> {
    #[cfg(test)]
    fn add(&self, item: T) -> Result<()> {
        self.add_sized(item, std::mem::size_of::<T>())
    }
    pub fn add_sized(&self, item: T, bytes: usize) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::invalid("Attribution event ingress poisoned."))?;
        if state.failure.is_none() {
            if state.items.len() == CAPACITY || bytes > BYTE_CAPACITY.saturating_sub(state.bytes) {
                state.overflowed = true;
            } else {
                state.bytes += bytes;
                state.items.push(item);
            }
        }
        Ok(())
    }
    pub fn fail(&self, error: Error) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::invalid("Attribution event ingress poisoned."))?;
        if state.failure.is_none() {
            state.failure = Some(error);
        }
        Ok(())
    }
    /// Only a consumer that rebuilds a complete native snapshot may acknowledge
    /// lost events. Malformed input/native failures remain terminal.
    pub fn drain(&self, check_health: impl FnOnce() -> Result<bool>) -> Result<EventBatch<T>> {
        {
            let state = self
                .state
                .lock()
                .map_err(|_| Error::invalid("Attribution event ingress poisoned."))?;
            if let Some(error) = &state.failure {
                return Err(observation_error(error));
            }
        }
        let discontinuity = match check_health() {
            Ok(discontinuity) => discontinuity,
            Err(error) => {
                self.fail(error)?;
                false
            }
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::invalid("Attribution event ingress poisoned."))?;
        if let Some(error) = &state.failure {
            return Err(observation_error(error));
        }
        let discontinuity = discontinuity || state.overflowed;
        state.overflowed = false;
        state.bytes = 0;
        Ok(EventBatch {
            items: std::mem::take(&mut state.items),
            discontinuity,
        })
    }
}

fn observation_error(error: &Error) -> Error {
    Error::invalid(format!(
        "Application-routing process observation failed: {error}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_requires_reconciliation_and_is_acknowledged_once() {
        let queue = EventQueue::default();
        for value in 0..=CAPACITY {
            queue.add(value).unwrap();
        }
        let batch = queue.drain(|| Ok(false)).unwrap();
        assert!(batch.discontinuity);
        assert_eq!(batch.items.len(), CAPACITY);
        queue.add(42).unwrap();
        let batch = queue.drain(|| Ok(false)).unwrap();
        assert!(!batch.discontinuity);
        assert_eq!(batch.items, [42]);
    }

    #[test]
    fn malformed_process_events_still_fail_closed() {
        let queue = EventQueue::<()>::default();
        queue.fail(Error::invalid("Malformed event")).unwrap();
        assert!(queue
            .drain(|| Ok(true))
            .unwrap_err()
            .to_string()
            .contains("Malformed event"));
    }

    #[test]
    fn health_callback_can_deliver_events_while_reporting_loss() {
        let queue = EventQueue::default();
        let batch = queue
            .drain(|| {
                queue.add(7)?;
                Ok(true)
            })
            .unwrap();
        assert!(batch.discontinuity);
        assert_eq!(batch.items, [7]);
    }
    #[test]
    fn variable_size_events_are_bounded_by_bytes_before_the_count_limit() {
        let queue = EventQueue::default();
        queue.add_sized(1, BYTE_CAPACITY).unwrap();
        queue.add_sized(2, 1).unwrap();
        let batch = queue.drain(|| Ok(false)).unwrap();
        assert!(batch.discontinuity);
        assert_eq!(batch.items, [1]);
        queue.add_sized(3, 1).unwrap();
        let batch = queue.drain(|| Ok(false)).unwrap();
        assert!(!batch.discontinuity);
        assert_eq!(batch.items, [3]);
    }
}
