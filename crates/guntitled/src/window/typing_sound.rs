use std::{
    collections::HashMap,
    fs,
    io::{self, Cursor, ErrorKind},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use gpui::{KeyDownEvent, Window};
use rodio::{
    Decoder, OutputStream, OutputStreamBuilder, Source, buffer::SamplesBuffer, cpal::BufferSize,
    source::Done,
};
use tempfile::NamedTempFile;
use untitled_core::editor::Mode;
use untitled_host::runtime_log::failure;

use super::Workspace;

const SETTING: &str = "gui-typing-sound.json";

pub(super) fn load_enabled(session: &Path) -> io::Result<bool> {
    match fs::read(session.with_file_name(SETTING)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn save_enabled(session: &Path, enabled: bool) -> io::Result<()> {
    let mut tmp = NamedTempFile::new_in(session.parent().unwrap())?;
    serde_json::to_writer(&mut tmp, &enabled)?;
    tmp.persist(session.with_file_name(SETTING))?;
    Ok(())
}

impl Workspace {
    pub(super) fn toggle_typing_sound(&mut self) {
        self.typing_sound_enabled = !self.typing_sound_enabled;
        self.typing_sound = TypingSound::open(self.typing_sound_enabled);
        let msg = &mut self.session.active().msg;
        *msg = if !self.typing_sound_enabled {
            "Typing sound off"
        } else if self.typing_sound.is_some() {
            "Typing sound on: Turquoise Tealios (Insert mode)"
        } else {
            "Typing sound enabled but audio output unavailable"
        }
        .into();
        if let Err(err) = save_enabled(&self.file, self.typing_sound_enabled) {
            failure("gui.typing_sound_save_failed", &err);
            msg.push_str(" (setting not saved)");
        }
    }

    pub(super) fn insert_sound(&mut self, w: &Window) -> Option<&mut TypingSound> {
        let sound = self.typing_sound.as_mut()?;
        if w.is_window_active()
            && self.handle.is_focused(w)
            && self.terminal.focused().is_none()
            && self.session.active().mode() == Mode::Insert
        {
            Some(sound)
        } else {
            sound.reset();
            None
        }
    }
}

pub(super) struct TypingSound {
    stream: OutputStream,
    playing: Arc<AtomicUsize>,
    keys: Tealios,
}

impl TypingSound {
    pub(super) fn open(enabled: bool) -> Option<Self> {
        if !enabled {
            return None;
        }
        let mut stream = OutputStreamBuilder::from_default_device()
            .ok()?
            .with_buffer_size(BufferSize::Fixed(256))
            .open_stream_or_fallback()
            .ok()?;
        stream.log_on_drop(false);
        Some(Self {
            stream,
            playing: Arc::default(),
            keys: Tealios::load(),
        })
    }

    fn play(&self, clip: SamplesBuffer) {
        // Also bound pending sounds if a disconnected device stops consuming samples.
        if self.playing.load(Ordering::Relaxed) < 8 {
            self.playing.fetch_add(1, Ordering::Relaxed);
            self.stream
                .mixer()
                .add(Done::new(clip, self.playing.clone()));
        }
    }

    pub(super) fn press(&mut self, ev: &KeyDownEvent) {
        if let Some(clip) = self.keys.press(ev) {
            self.play(clip);
        }
    }

    pub(super) fn release(&mut self, key: &str) {
        if let Some(clip) = self.keys.held.remove(key) {
            self.play(clip);
        }
    }

    pub(super) fn reset(&mut self) {
        self.keys.held.clear();
    }
}

struct Tealios {
    letters: [SamplesBuffer; 5],
    letter_up: SamplesBuffer,
    space: [SamplesBuffer; 2],
    enter: [SamplesBuffer; 2],
    backspace: [SamplesBuffer; 2],
    held: HashMap<String, SamplesBuffer>,
}

impl Tealios {
    fn load() -> Self {
        fn decode(bytes: &'static [u8]) -> SamplesBuffer {
            let wav = Decoder::new_wav(Cursor::new(bytes)).expect("embedded Tealios WAV");
            SamplesBuffer::new(
                wav.channels(),
                wav.sample_rate(),
                wav.amplify(0.65).collect::<Vec<_>>(),
            )
        }
        macro_rules! clip {
            ($id:literal) => {
                decode(include_bytes!(concat!(
                    "../../../../assets/tealios/",
                    $id,
                    ".wav"
                )))
            };
        }
        Self {
            letters: [clip!(1), clip!(2), clip!(3), clip!(4), clip!(5)],
            letter_up: clip!(101),
            space: [clip!(201), clip!(251)],
            enter: [clip!(301), clip!(351)],
            backspace: [clip!(401), clip!(451)],
            held: HashMap::new(),
        }
    }

    fn press(&mut self, ev: &KeyDownEvent) -> Option<SamplesBuffer> {
        let key = &ev.keystroke;
        // GPUI on X11 drops synthetic key-ups but does not set is_held.
        if ev.is_held || self.held.contains_key(&key.key) {
            return None;
        }
        let mods = key.modifiers;
        if mods.control || mods.platform || mods.alt || mods.function {
            return None;
        }
        let [down, up] = match key.key.as_str() {
            "space" => self.space.each_ref(),
            "enter" => self.enter.each_ref(),
            "backspace" => self.backspace.each_ref(),
            name if name == "tab" || name.chars().count() == 1 => {
                let index = fastrand::usize(..self.letters.len());
                [&self.letters[index], &self.letter_up]
            }
            _ => return None,
        };
        self.held.insert(key.key.clone(), up.clone());
        Some(down.clone())
    }
}

#[test]
fn typing_sound_defaults_to_off_and_remembers_both_choices() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session-v3.sqlite");
    assert!(!load_enabled(&session).unwrap());
    for enabled in [true, false] {
        save_enabled(&session, enabled).unwrap();
        assert_eq!(load_enabled(&session).unwrap(), enabled);
    }
}

#[test]
fn only_initial_typing_presses_arm_a_matching_release() {
    use gpui::Keystroke;

    let mut keys = Tealios::load();
    let mut event = KeyDownEvent {
        keystroke: Keystroke::default(),
        is_held: false,
    };
    for key in ["escape", "left", "f2"] {
        event.keystroke.key = key.into();
        assert!(keys.press(&event).is_none());
    }
    event.keystroke.key = "v".into();
    event.keystroke.modifiers.control = true;
    assert!(keys.press(&event).is_none());
    event.keystroke.modifiers.control = false;
    event.is_held = true;
    assert!(keys.press(&event).is_none());
    assert!(keys.held.is_empty());

    event.is_held = false;
    event.keystroke.modifiers.shift = true;
    assert!(keys.press(&event).unwrap().any(|s| s != 0.));
    assert!(keys.press(&event).is_none());
    event.keystroke.key = "space".into();
    assert!(keys.press(&event).unwrap().eq(keys.space[0].clone()));
    assert!(keys.held.remove("v").unwrap().eq(keys.letter_up.clone()));
    assert!(keys.held.remove("space").unwrap().eq(keys.space[1].clone()));
}
