//! When a request is answered.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zerocopy::IntoBytes;

use crate::virtio_gpu::{RESP_ERR_UNSPEC, ctrl_hdr, reply, split};

/// A request's answer, which the guest gets once its last clone is dropped: whoever works for the request, or
/// reads memory that the guest may use again after it, holds one.
#[derive(Clone)]
pub struct Answer(Arc<Held>);

/// Takes an answer's bytes to the guest.
type Give = Box<dyn FnOnce(&[u8]) + Send + Sync>;

struct Held {
    bytes: Mutex<Vec<u8>>,
    refused: AtomicBool,
    give: Option<Give>,
}

impl Answer {
    /// An answer that `give` takes to the guest.
    pub fn new(give: impl FnOnce(&[u8]) + Send + Sync + 'static) -> Answer {
        Answer(Arc::new(Held {
            bytes: Mutex::default(),
            refused: AtomicBool::new(false),
            give: Some(Box::new(give)),
        }))
    }

    /// The answer is `bytes`, unless something for the request fails.
    pub fn set(&self, bytes: &[u8]) {
        *self.0.bytes.lock().unwrap() = bytes.to_vec();
    }

    /// Something for the request failed: the answer is an error.
    pub fn refuse(&self) {
        self.0.refused.store(true, Ordering::Relaxed);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(self.bytes.get_mut().unwrap());
        if *self.refused.get_mut()
            && let Some((hdr, _)) = split::<ctrl_hdr>(&bytes)
        {
            bytes = reply(RESP_ERR_UNSPEC, &hdr).as_bytes().to_vec();
        }
        if let Some(give) = self.give.take() {
            give(&bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::virtio_gpu::RESP_OK_NODATA;

    #[test]
    fn an_answer_is_given_once_when_its_last_clone_goes() {
        let ok = reply(RESP_OK_NODATA, &ctrl_hdr::default());
        for refused in [false, true] {
            let (given, answers) = mpsc::channel();
            let answer = Answer::new(move |bytes| given.send(bytes.to_vec()).unwrap());
            let copy = answer.clone();
            if refused {
                copy.refuse();
            }
            answer.set(ok.as_bytes());
            drop(answer);
            assert!(answers.try_recv().is_err());
            drop(copy);
            let (hdr, _) = split::<ctrl_hdr>(&answers.recv().unwrap()).unwrap();
            let expected = if refused {
                RESP_ERR_UNSPEC
            } else {
                RESP_OK_NODATA
            };
            assert_eq!(hdr.type_, expected);
            assert!(answers.recv().is_err());
        }
    }
}
