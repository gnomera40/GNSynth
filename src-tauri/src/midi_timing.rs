use std::{
    cell::Cell,
    cmp::Reverse,
    collections::BinaryHeap,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CAPACITY: usize = 8192;
type Packet = (Instant, u64, usize, u32, u64);
type SendMidi = fn(usize, u32);

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn render_at<T>(deadline: Instant, render: impl FnOnce() -> T) -> T {
    DEADLINE.with(|slot| {
        let previous = slot.replace(Some(deadline));
        let result = render();
        slot.set(previous);
        result
    })
}

struct OutputState {
    handles: [AtomicUsize; 16],
    started: Instant,
    last_sent_ms: [AtomicU64; 16],
    generation: [AtomicU64; 16],
    overflow: [AtomicUsize; 16],
    sending: Mutex<()>,
    pending: AtomicUsize,
}

pub struct Scheduler {
    sender: Option<SyncSender<Packet>>,
    worker: Option<JoinHandle<()>>,
    state: Arc<OutputState>,
    sequence: AtomicU64,
    pub routes: AtomicUsize,
    pub trim_ms: AtomicI32,
    pub latency_ms: AtomicU64,
    pub playing: AtomicBool,
}

impl Scheduler {
    pub fn new(send: SendMidi) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(CAPACITY);
        let state = Arc::new(OutputState {
            handles: std::array::from_fn(|_| AtomicUsize::new(0)),
            started: Instant::now(),
            last_sent_ms: std::array::from_fn(|_| AtomicU64::new(0)),
            generation: std::array::from_fn(|_| AtomicU64::new(0)),
            overflow: std::array::from_fn(|_| AtomicUsize::new(0)),
            sending: Mutex::new(()),
            pending: AtomicUsize::new(0),
        });
        let worker_state = state.clone();
        let worker = thread::Builder::new().name("gnsynth-midi-timing".into())
            .spawn(move || dispatch(receiver, &worker_state, send))?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
            state,
            sequence: AtomicU64::new(0),
            routes: AtomicUsize::new(0),
            trim_ms: AtomicI32::new(0),
            latency_ms: AtomicU64::new(0),
            playing: AtomicBool::new(false),
        })
    }

    pub fn schedule(&self, handle: usize, message: u32) {
        if !self.playing.load(Ordering::Acquire) { return; }
        let channel = (message & 0x0f) as usize;
        let generation = self.state.generation[channel].load(Ordering::Acquire);
        if self.state.handles[channel].load(Ordering::Acquire) != handle { return; }
        let deadline = DEADLINE.with(|slot| slot.get()).unwrap_or_else(Instant::now);
        if self.state.pending.fetch_add(1, Ordering::Relaxed) < CAPACITY {
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
            if self.sender.as_ref().unwrap().try_send((deadline, sequence, handle, message, generation)).is_ok() {
                return;
            }
        }
        self.state.pending.fetch_sub(1, Ordering::Relaxed);
        self.state.generation[channel].fetch_add(1, Ordering::AcqRel);
        self.state.overflow[channel].store(handle, Ordering::Release);
    }

    pub fn cancel(&self, channel: usize) {
        self.state.generation[channel].fetch_add(1, Ordering::AcqRel);
        // Finish any send already in progress before the caller sends all-notes-off.
        let _sending = self.state.sending.lock().unwrap_or_else(|error| error.into_inner());
        self.state.last_sent_ms[channel].store(0, Ordering::Relaxed);
        self.state.overflow[channel].store(0, Ordering::Release);
    }

    pub fn recent_activity(&self) -> [bool; 16] {
        let now = self.state.started.elapsed().as_millis() as u64 + 1;
        std::array::from_fn(|channel| {
            let last = self.state.last_sent_ms[channel].load(Ordering::Relaxed);
            last != 0 && now.saturating_sub(last) <= 150
        })
    }

    pub fn set_handle(&self, channel: usize, handle: usize) {
        self.state.handles[channel].store(handle, Ordering::Release);
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

fn dispatch(receiver: Receiver<Packet>, state: &OutputState, send: SendMidi) {
    let mut queue = BinaryHeap::<Reverse<Packet>>::with_capacity(CAPACITY);
    loop {
        queue.extend(receiver.try_iter().take(CAPACITY).map(Reverse));
        for (channel, overflow) in state.overflow.iter().enumerate() {
            if overflow.load(Ordering::Acquire) == 0 { continue; }
            let _sending = state.sending.lock().unwrap_or_else(|error| error.into_inner());
            let handle = overflow.swap(0, Ordering::AcqRel);
            if handle != 0 {
                for controller in [64, 120, 123] {
                    send(handle, 0xb0 | channel as u32 | (controller << 8));
                }
            }
        }

        if let Some(&Reverse((deadline, _, handle, message, generation))) = queue.peek() {
            let channel = (message & 0x0f) as usize;
            if state.generation[channel].load(Ordering::Acquire) != generation || deadline <= Instant::now() {
                queue.pop();
                state.pending.fetch_sub(1, Ordering::Relaxed);
                let _sending = state.sending.lock().unwrap_or_else(|error| error.into_inner());
                if state.generation[channel].load(Ordering::Acquire) == generation {
                    send(handle, message);
                    state.last_sent_ms[channel].store(state.started.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
                }
                continue;
            }
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(packet) => queue.push(Reverse(packet)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match receiver.recv() {
                Ok(packet) => queue.push(Reverse(packet)),
                Err(_) => return,
            }
        }
    }
}

#[derive(Default)]
pub struct PresentationClock {
    next: Option<Instant>,
}

impl PresentationClock {
    pub fn start(&mut self, now: Instant, latency: Duration, block: Duration) -> Instant {
        let measured = now + latency;
        let limit = (block / 4).min(Duration::from_micros(750));
        let first = match self.next {
            Some(predicted) if measured >= predicted => {
                let gap = measured.duration_since(predicted);
                if gap > Duration::from_millis(80) { measured } else { predicted + gap.min(limit) }
            }
            Some(predicted) => predicted - predicted.duration_since(measured).min(limit),
            _ => measured,
        }.max(now);
        self.next = Some(first + block);
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_deadlines_keep_message_order_and_ignore_cancelled_routes() {
        static SENT: Mutex<Vec<(u32, Instant)>> = Mutex::new(Vec::new());
        fn record(_: usize, message: u32) {
            SENT.lock().unwrap().push((message, Instant::now()));
        }
        let scheduler = Scheduler::new(record).unwrap();
        scheduler.set_handle(0, 1);
        scheduler.set_handle(1, 2);
        scheduler.playing.store(true, Ordering::Release);
        let now = Instant::now();
        let early = now + Duration::from_millis(50);
        let late = now + Duration::from_millis(75);
        render_at(late, || scheduler.schedule(1, 0x003c80));
        render_at(early, || {
            scheduler.schedule(1, 0x0005c0);
            scheduler.schedule(1, 0x643c90);
            scheduler.schedule(2, 0x643c91);
            scheduler.schedule(3, 0x643c90);
        });
        scheduler.cancel(1);
        let timeout = now + Duration::from_secs(2);
        while SENT.lock().unwrap().len() < 3 && Instant::now() < timeout {
            thread::sleep(Duration::from_millis(2));
        }
        drop(scheduler);
        let packets = SENT.lock().unwrap();
        assert_eq!(packets.iter().map(|(bytes, _)| *bytes).collect::<Vec<_>>(), [0x0005c0, 0x643c90, 0x003c80]);
        assert!(packets[0].1 >= early && packets[1].1 >= early && packets[2].1 >= late);
    }

    #[test]
    fn presentation_clock_smooths_callback_jitter() {
        let mut clock = PresentationClock::default();
        let now = Instant::now();
        let latency = Duration::from_millis(20);
        let block = Duration::from_millis(10);
        assert_eq!(clock.start(now, latency, block), now + latency);
        let predicted = now + latency + block;
        let corrected = clock.start(now + Duration::from_millis(13), latency, block);
        assert_eq!(corrected, predicted + Duration::from_micros(750));
    }
}
