use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(90);

struct Request {
    id: String,
    started: Instant,
    approved: Option<bool>,
}

#[derive(Default)]
pub(super) struct Access {
    pending: Option<Request>,
    last_request: Option<Instant>,
}

impl Access {
    pub fn start(&mut self) -> Result<(String, String), &'static str> {
        if self.pending.as_ref().is_some_and(|r| r.started.elapsed() < TTL)
            || self.last_request.is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            return Err("Another request is pending or too recent. Try again shortly.");
        }
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let code = format!("{:06}", OsRng.next_u32() % 1_000_000);
        let started = Instant::now();
        self.last_request = Some(started);
        self.pending = Some(Request { id: id.clone(), started, approved: None });
        Ok((id, code))
    }

    pub fn decide(&mut self, id: &str, approved: bool) -> Result<(), &'static str> {
        let request = self.pending.as_mut()
            .filter(|r| r.id == id && r.started.elapsed() < TTL && r.approved.is_none())
            .ok_or("This web request is no longer pending.")?;
        request.approved = Some(approved);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn poll(&mut self, id: &str, cancel: bool, session: impl FnOnce() -> Result<String, String>) -> Value {
        let Some(request) = self.pending.as_ref().filter(|r| r.id == id) else {
            return json!({"error":"Request expired or canceled."});
        };
        if cancel || request.started.elapsed() >= TTL {
            self.clear();
            return json!({"error":"Request expired or canceled."});
        }
        let Some(approved) = request.approved else {
            return json!({"pending":true});
        };
        self.clear();
        if !approved {
            return json!({"error":"The app declined your request."});
        }
        match session() {
            Ok(token) => json!({"token":token}),
            Err(_) => json!({"error":"Could not start a session."}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_is_bound_to_one_request_and_consumed_once() {
        let mut access = Access::default();
        let (id, _) = access.start().unwrap();
        assert!(access.start().is_err());
        assert_eq!(access.poll(&id, false, || panic!())["pending"], true);
        assert!(access.decide("other", true).is_err());
        access.decide(&id, true).unwrap();
        assert!(access.decide(&id, false).is_err());
        assert!(access.poll("other", false, || panic!())["error"].is_string());
        assert_eq!(access.poll(&id, false, || Ok("ok".into()))["token"], "ok");
        assert!(access.poll(&id, false, || panic!())["error"].is_string());
    }

    #[test]
    fn decline_cancel_and_expiry_never_create_sessions() {
        for case in 0..3 {
            let mut access = Access::default();
            let (id, _) = access.start().unwrap();
            access.decide(&id, case != 0).unwrap();
            if case == 2 {
                access.pending.as_mut().unwrap().started -= TTL;
            }
            assert!(access.poll(&id, case == 1, || panic!())["error"].is_string());
            assert!(access.decide(&id, true).is_err());
        }
    }
}
