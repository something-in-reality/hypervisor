//! What waits for the renderer's fences.

use std::collections::HashMap;

use super::{Fence, Ring};

/// What waits for the renderer's fences, let go of by being dropped.
pub(super) struct Fences<T> {
    pending: Vec<(Fence, T)>,
    /// Each ring's last signalled fence.
    signalled: HashMap<Ring, u64>,
}

impl<T> Default for Fences<T> {
    fn default() -> Self {
        Fences {
            pending: Vec::new(),
            signalled: HashMap::new(),
        }
    }
}

impl<T> Fences<T> {
    /// Holds `waiting` until `fence`, which may have signalled already.
    pub fn hold(&mut self, fence: Fence, waiting: T) {
        let last = self.signalled.get(&fence.ring);
        if last.is_none_or(|&last| fence.fence_id > last) {
            self.pending.push((fence, waiting));
        }
    }

    /// `fence` signalled, and every earlier one of its ring with it.
    pub fn signal(&mut self, fence: Fence) {
        let last = self.signalled.entry(fence.ring).or_default();
        *last = fence.fence_id.max(*last);
        let last = *last;
        self.pending
            .retain(|(held, _)| held.ring != fence.ring || held.fence_id > last);
    }

    /// Context `ctx_id` is gone, and its rings with it.
    pub fn end(&mut self, ctx_id: u32) {
        self.signalled.retain(|ring, _| ring.ctx_id != ctx_id);
        self.pending
            .retain(|(fence, _)| fence.ring.ctx_id != ctx_id);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[derive(Clone, Debug)]
    enum Step {
        Hold(Fence),
        Signal(Fence),
        End(u32),
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let fence = || {
            (0u32..2, 0u8..2, 1u64..8).prop_map(|(ctx_id, ring_idx, fence_id)| Fence {
                ring: Ring { ctx_id, ring_idx },
                fence_id,
            })
        };
        let step = prop_oneof![
            3 => fence().prop_map(Step::Hold),
            3 => fence().prop_map(Step::Signal),
            1 => (0u32..2).prop_map(Step::End),
        ];
        proptest::collection::vec(step, 0..40)
    }

    proptest! {
        /// A request waits exactly until its fence or a later one of its ring signals, or its context goes; and
        /// a context's rings begin anew after it went.
        #[test]
        fn a_request_waits_for_its_fence(steps in steps()) {
            let mut fences = Fences::default();
            // Each request's fence and its number, and what signalled since its context began.
            let (mut waiting, mut signalled) = (Vec::new(), Vec::<Fence>::new());
            for (number, step) in steps.into_iter().enumerate() {
                match step {
                    Step::Hold(fence) => {
                        fences.hold(fence, number);
                        waiting.push((fence, number));
                    }
                    Step::Signal(fence) => {
                        fences.signal(fence);
                        signalled.push(fence);
                    }
                    Step::End(ctx_id) => {
                        fences.end(ctx_id);
                        waiting.retain(|(fence, _)| fence.ring.ctx_id != ctx_id);
                        signalled.retain(|fence| fence.ring.ctx_id != ctx_id);
                    }
                }
                waiting.retain(|(fence, _)| {
                    !signalled.iter().any(|s| s.ring == fence.ring && s.fence_id >= fence.fence_id)
                });
                prop_assert_eq!(&fences.pending, &waiting);
            }
        }
    }
}
