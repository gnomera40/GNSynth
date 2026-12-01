use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Mutex, OnceLock,
    },
};

pub const PORT_COUNT: u32 = 4;
pub const ID_PREFIX: &str = "android-virtual-";
const RESET_PACKET: i64 = 1 << 32;
pub static ENABLED: AtomicBool = AtomicBool::new(true);
static OPEN_OUTPUTS: AtomicU32 = AtomicU32::new(0);

pub fn output_available(port: u32) -> bool {
    ENABLED.load(Ordering::Acquire) && OPEN_OUTPUTS.load(Ordering::Acquire) & (1 << port) != 0
}

#[no_mangle]
pub extern "system" fn Java_com_pixelprints_gnsynth_AndroidMidiPlayback_setOpenOutputs(
    _env: *mut c_void,
    _object: *mut c_void,
    mask: i32,
) {
    OPEN_OUTPUTS.store(mask as u32, Ordering::Release);
}

struct MidiQueue {
    sender: SyncSender<u32>,
    receiver: Mutex<Receiver<u32>>,
    overflowed: AtomicBool,
}

impl MidiQueue {
    fn new(capacity: usize) -> Self {
        let (sender, receiver) = sync_channel(capacity);
        Self { sender, receiver: Mutex::new(receiver), overflowed: AtomicBool::new(false) }
    }

    fn push(&self, port: u32, message: u32) {
        if self.sender.try_send((port << 24) | (message & 0x00ff_ffff)).is_err() {
            self.overflowed.store(true, Ordering::Release);
        }
    }

    fn next_packet(&self) -> i64 {
        let receiver = self.receiver.lock().unwrap_or_else(|error| error.into_inner());
        let packet = receiver.recv().expect("MIDI sender lives as long as the queue");
        if self.overflowed.swap(false, Ordering::AcqRel) {
            // An overrun can drop a note-off. Discard the stale backlog and
            // have the Android worker release all notes before sending more.
            let _ = receiver.try_iter().take(1024).count();
            RESET_PACKET
        } else {
            i64::from(packet)
        }
    }
}

fn queue() -> &'static MidiQueue {
    static QUEUE: OnceLock<MidiQueue> = OnceLock::new();
    QUEUE.get_or_init(|| MidiQueue::new(1024))
}

pub fn send_short(port: u32, message: u32) {
    if output_available(port) {
        queue().push(port, message);
    }
}

// Kotlin calls this on a dedicated output worker. No JNI objects are needed.
#[no_mangle]
pub extern "system" fn Java_com_pixelprints_gnsynth_AndroidMidiPlayback_nextPacket(
    _env: *mut c_void,
    _object: *mut c_void,
) -> i64 {
    queue().next_packet()
}
