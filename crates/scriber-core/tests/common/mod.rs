//! Fakes for every port, gathered in a [`World`] that lends them out as the
//! core's [`Ports`]. Each fake records what it was asked and can be told to
//! fail, so a test sets up exactly the world it needs.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read};
use std::sync::Arc;

use scriber_core::cleanup;
use scriber_core::dictation::{Job, Outcome};
use scriber_core::model::InputDevices;
use scriber_core::ports::{
    Captured, Cleaner, Clipboard, Clock, Downloader, Encoder, Files, JobQueue, Lexicon, Library,
    LocalTime, Phrase, PortError, Ports, Recorder, Summarizer, Transcriber,
};
use scriber_core::store::{VOCABULARY, segment_index, segment_path};

/// `n` samples of a loud square wave (RMS 0.5): never silent.
pub(crate) fn speech(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
        .collect()
}

/// `seconds` of speech at 16 kHz mono, as the recorder would capture it.
pub(crate) fn captured_speech(seconds: usize) -> Captured {
    Captured::new(speech(seconds.saturating_mul(16_000)), 1, 16_000)
}

/// A microphone. Each `stop` hands over the next queued capture (one second
/// of speech when the queue is empty). `start` logs the device asked for in
/// `opened`, fails with "gone" for a device in `unavailable`, then with
/// `start_error` when set, and otherwise answers `answers_as` when set, else
/// the device asked for ("Fake Mic" for the default); it logs each `split_ms`
/// in `splits`. `take_closed` drains `closed`.
#[derive(Default)]
pub(crate) struct FakeRecorder {
    pub(crate) captures: RefCell<VecDeque<Result<Captured, String>>>,
    pub(crate) start_error: RefCell<Option<String>>,
    pub(crate) calls: RefCell<Vec<&'static str>>,
    pub(crate) opened: RefCell<Vec<String>>,
    pub(crate) unavailable: RefCell<Vec<String>>,
    pub(crate) answers_as: RefCell<Option<String>>,
    pub(crate) closed: RefCell<VecDeque<Captured>>,
    pub(crate) splits: RefCell<Vec<u64>>,
}

impl Recorder for FakeRecorder {
    fn start(&self, device: &str, split_ms: u64) -> Result<String, PortError> {
        self.calls.borrow_mut().push("start");
        self.splits.borrow_mut().push(split_ms);
        self.opened.borrow_mut().push(device.to_string());
        if self.unavailable.borrow().iter().any(|d| d == device) {
            return Err(PortError("gone".to_string()));
        }
        if let Some(e) = self.start_error.borrow().clone() {
            return Err(PortError(e));
        }
        Ok(self.answers_as.borrow().clone().unwrap_or_else(|| {
            if device.is_empty() {
                "Fake Mic".to_string()
            } else {
                device.to_string()
            }
        }))
    }

    fn inputs(&self) -> Result<InputDevices, PortError> {
        Ok(InputDevices::new(Some("Fake Mic".to_string()), []))
    }

    fn stop(&self) -> Result<Captured, PortError> {
        self.calls.borrow_mut().push("stop");
        self.captures
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(captured_speech(1)))
            .map_err(PortError)
    }

    fn take_closed(&self) -> Vec<Captured> {
        self.calls.borrow_mut().push("take_closed");
        self.closed.borrow_mut().drain(..).collect()
    }

    fn on_split(&self, _notify: Arc<dyn Fn() + Send + Sync>) {
        self.calls.borrow_mut().push("on_split");
    }
}

/// A transcriber that answers from `phrases` first, then from `answers` as
/// one phrase spanning the audio ("segment N" when both are empty), and
/// records every call's sample count and prompt, warm-ups, initializer loads,
/// loaded-only calls, residency, reversible releases and terminal close.
#[derive(Default)]
pub(crate) struct FakeTranscriber {
    pub(crate) missing: RefCell<Option<String>>,
    pub(crate) answers: RefCell<VecDeque<Result<String, String>>>,
    pub(crate) phrases: RefCell<VecDeque<Vec<Phrase>>>,
    pub(crate) calls: RefCell<Vec<(usize, Option<String>)>>,
    pub(crate) loaded_calls: RefCell<Vec<(usize, Option<String>)>>,
    pub(crate) warms: Cell<u32>,
    pub(crate) loads: Cell<u32>,
    pub(crate) loaded: Cell<bool>,
    pub(crate) closed: Cell<bool>,
    pub(crate) warm_error: RefCell<Option<String>>,
}

impl FakeTranscriber {
    fn decode(&self, samples: &[f32], prompt: Option<&str>) -> Result<Vec<Phrase>, PortError> {
        let n = self.calls.borrow().len();
        self.calls
            .borrow_mut()
            .push((samples.len(), prompt.map(str::to_string)));
        if let Some(phrases) = self.phrases.borrow_mut().pop_front() {
            return Ok(phrases);
        }
        self.answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(format!(" segment {n} ")))
            .map(|text| {
                vec![Phrase {
                    text,
                    start: 0,
                    end: samples.len(),
                }]
            })
            .map_err(PortError)
    }
}

impl Transcriber for FakeTranscriber {
    fn missing_model(&self) -> Option<String> {
        self.missing.borrow().clone()
    }

    fn is_loaded(&self) -> bool {
        self.loaded.get()
    }

    fn warm(&self) -> Result<(), PortError> {
        self.warms.set(self.warms.get().saturating_add(1));
        if self.closed.get() {
            return Err(PortError::from(scriber_core::sync::Closed));
        }
        if let Some(e) = self.warm_error.borrow().clone() {
            return Err(PortError(e));
        }
        if !self.loaded.get() {
            self.loads.set(self.loads.get().saturating_add(1));
            self.loaded.set(true);
        }
        Ok(())
    }

    fn transcribe(&self, samples: &[f32], prompt: Option<&str>) -> Result<Vec<Phrase>, PortError> {
        if self.closed.get() {
            return Err(PortError::from(scriber_core::sync::Closed));
        }
        if !self.loaded.get() {
            self.loads.set(self.loads.get().saturating_add(1));
            self.loaded.set(true);
        }
        self.decode(samples, prompt)
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        prompt: Option<&str>,
    ) -> Result<Vec<Phrase>, PortError> {
        if self.closed.get() {
            return Err(PortError::from(scriber_core::sync::Closed));
        }
        if !self.loaded.get() {
            return Err(PortError::from(scriber_core::sync::NotLoaded));
        }
        self.loaded_calls
            .borrow_mut()
            .push((samples.len(), prompt.map(str::to_string)));
        self.decode(samples, prompt)
    }

    fn release(&self) -> bool {
        self.loaded.replace(false)
    }

    fn unload(&self) -> bool {
        self.closed.set(true);
        self.loaded.replace(false)
    }
}

/// A data folder held in a map from path to contents, with a switch to make
/// each operation fail.
#[derive(Default)]
pub(crate) struct FakeFiles {
    pub(crate) files: RefCell<BTreeMap<String, Vec<u8>>>,
    pub(crate) fail_write: Cell<bool>,
    pub(crate) fail_read: Cell<bool>,
    pub(crate) fail_list: Cell<bool>,
    pub(crate) fail_remove: Cell<bool>,
    pub(crate) fail_append: Cell<bool>,
    pub(crate) fail_rename: Cell<bool>,
    pub(crate) fail_trash: Cell<bool>,
    /// Makes [`Files::trash`] fail for a folder ending with this.
    pub(crate) fail_trash_suffix: RefCell<Option<String>>,
    pub(crate) fail_move: Cell<bool>,
    /// Makes [`Files::move_folder`] fail when its `from` ends with this.
    pub(crate) fail_move_suffix: RefCell<Option<String>>,
    /// Folders moved via [`Files::move_folder`], as (from, to), in order.
    pub(crate) moved: RefCell<Vec<(String, String)>>,
    /// Folders moved to the Trash via [`Files::trash`], in order.
    pub(crate) trashed: RefCell<Vec<String>>,
    pub(crate) fail_reveal: Cell<bool>,
    /// Paths shown in the file manager via [`Files::reveal`], in order.
    pub(crate) revealed: RefCell<Vec<String>>,
    pub(crate) fail_open_url: Cell<bool>,
    /// URLs opened via [`Files::open_url`], in order.
    pub(crate) opened_urls: RefCell<Vec<String>>,
    /// Makes a write fail when its path ends with this.
    pub(crate) fail_write_suffix: RefCell<Option<String>>,
    /// Makes a read fail when its path ends with this.
    pub(crate) fail_read_suffix: RefCell<Option<String>>,
    /// Paths requested via [`Files::read`].
    pub(crate) reads: RefCell<Vec<String>>,
}

impl FakeFiles {
    /// Segment `index`'s bytes, if stored.
    pub(crate) fn segment(&self, index: u32) -> Option<Vec<u8>> {
        self.files.borrow().get(&segment_path(index)).cloned()
    }

    /// Stores segment `index` directly, as a previous run would have.
    pub(crate) fn put_segment(&self, index: u32, wav: Vec<u8>) {
        let _: Option<_> = self.files.borrow_mut().insert(segment_path(index), wav);
    }

    /// How many segments are stored.
    pub(crate) fn segments(&self) -> usize {
        let files = self.files.borrow();
        files
            .keys()
            .filter_map(|k| k.strip_prefix("segments/"))
            .filter(|name| segment_index(name).is_some())
            .count()
    }

    /// Writes (or with `None` deletes) the glossary.
    pub(crate) fn set_vocabulary(&self, text: Option<&str>) {
        let mut files = self.files.borrow_mut();
        let _: Option<_> = match text {
            Some(t) => files.insert(VOCABULARY.to_string(), t.as_bytes().to_vec()),
            None => files.remove(VOCABULARY),
        };
    }
}

impl Files for FakeFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        self.reads.borrow_mut().push(path.to_string());
        if self.fail_read.get()
            || self
                .fail_read_suffix
                .borrow()
                .as_deref()
                .is_some_and(|suffix| path.ends_with(suffix))
        {
            return Err(PortError("permission denied".to_string()));
        }
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| PortError("no such file".to_string()))
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        if self.fail_write.get()
            || self
                .fail_write_suffix
                .borrow()
                .as_deref()
                .is_some_and(|suffix| path.ends_with(suffix))
        {
            return Err(PortError("disk full".to_string()));
        }
        let _: Option<_> = self
            .files
            .borrow_mut()
            .insert(path.to_string(), bytes.to_vec());
        Ok(())
    }

    fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
        if self.fail_list.get() {
            return Err(PortError("permission denied".to_string()));
        }
        let prefix = format!("{folder}/");
        // Reversed, to prove the core does not rely on the order.
        Ok(self
            .files
            .borrow()
            .keys()
            .rev()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
            .collect())
    }

    fn remove(&self, path: &str) -> Result<(), PortError> {
        if self.fail_remove.get() {
            return Err(PortError("busy".to_string()));
        }
        let _: Option<_> = self.files.borrow_mut().remove(path);
        Ok(())
    }

    fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        if self.fail_append.get() {
            return Err(PortError("disk full".to_string()));
        }
        let mut files = self.files.borrow_mut();
        let file = files
            .get_mut(path)
            .ok_or_else(|| PortError("no such file".to_string()))?;
        file.extend_from_slice(bytes);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
        if self.fail_rename.get() {
            return Err(PortError("read-only volume".to_string()));
        }
        let mut files = self.files.borrow_mut();
        let bytes = files
            .remove(from)
            .ok_or_else(|| PortError("no such file".to_string()))?;
        let _: Option<_> = files.insert(to.to_string(), bytes);
        Ok(())
    }

    fn trash(&self, folder: &str) -> Result<(), PortError> {
        if self.fail_trash.get()
            || self
                .fail_trash_suffix
                .borrow()
                .as_deref()
                .is_some_and(|suffix| folder.ends_with(suffix))
        {
            return Err(PortError("the Trash is unavailable".to_string()));
        }
        let prefix = format!("{folder}/");
        let mut files = self.files.borrow_mut();
        let before = files.len();
        files.retain(|path, _| !path.starts_with(&prefix));
        if files.len() == before {
            return Err(PortError("no such folder".to_string()));
        }
        self.trashed.borrow_mut().push(folder.to_string());
        Ok(())
    }

    fn move_folder(&self, from: &str, to: &str) -> Result<(), PortError> {
        if self.fail_move.get()
            || self
                .fail_move_suffix
                .borrow()
                .as_deref()
                .is_some_and(|suffix| from.ends_with(suffix))
        {
            return Err(PortError("the folder is in use".to_string()));
        }
        let (from_prefix, to_prefix) = (format!("{from}/"), format!("{to}/"));
        let mut files = self.files.borrow_mut();
        if files.keys().any(|k| k == to || k.starts_with(&to_prefix)) {
            return Err(PortError("something is already there".to_string()));
        }
        let moving: Vec<String> = files
            .keys()
            .filter(|k| k.starts_with(&from_prefix))
            .cloned()
            .collect();
        if moving.is_empty() {
            return Err(PortError("no such folder".to_string()));
        }
        for path in moving {
            if let Some(bytes) = files.remove(&path) {
                let rest = path.strip_prefix(&from_prefix).unwrap_or_default();
                let _: Option<_> = files.insert(format!("{to}/{rest}"), bytes);
            }
        }
        self.moved
            .borrow_mut()
            .push((from.to_string(), to.to_string()));
        Ok(())
    }

    fn reveal(&self, path: &str) -> Result<(), PortError> {
        if self.fail_reveal.get() {
            return Err(PortError("the Finder is unavailable".to_string()));
        }
        let prefix = format!("{path}/");
        let there = self
            .files
            .borrow()
            .keys()
            .any(|k| k == path || k.starts_with(&prefix));
        if !there {
            return Err(PortError("nothing is there".to_string()));
        }
        self.revealed.borrow_mut().push(path.to_string());
        Ok(())
    }

    fn open_url(&self, url: &str) -> Result<(), PortError> {
        if self.fail_open_url.get() {
            return Err(PortError("System Settings is unavailable".to_string()));
        }
        self.opened_urls.borrow_mut().push(url.to_string());
        Ok(())
    }
}

/// A network that serves `blocks` for any URL, one per read, then fails the
/// read with `error` if it is set; refuses the request with `refuse`; and
/// records every URL asked for. `interrupt` makes the first read fail with
/// `Interrupted`, which a reader is expected to retry.
#[derive(Default)]
pub(crate) struct FakeDownloader {
    pub(crate) blocks: RefCell<Vec<Vec<u8>>>,
    pub(crate) error: RefCell<Option<String>>,
    pub(crate) refuse: RefCell<Option<String>>,
    pub(crate) interrupt: Cell<bool>,
    pub(crate) urls: RefCell<Vec<String>>,
}

/// The body [`FakeDownloader`] answers with.
struct FakeBody(VecDeque<io::Result<Vec<u8>>>);

impl Read for FakeBody {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(next) = self.0.pop_front() else {
            return Ok(0);
        };
        let bytes = next?;
        // Every fake block fits the reader's buffer.
        buffer
            .iter_mut()
            .zip(&bytes)
            .for_each(|(to, from)| *to = *from);
        Ok(bytes.len().min(buffer.len()))
    }
}

impl Downloader for FakeDownloader {
    fn open(&self, url: &str) -> Result<Box<dyn Read>, PortError> {
        self.urls.borrow_mut().push(url.to_string());
        if let Some(e) = self.refuse.borrow().clone() {
            return Err(PortError(e));
        }
        let mut reads: VecDeque<io::Result<Vec<u8>>> = VecDeque::new();
        if self.interrupt.get() {
            reads.push_back(Err(io::ErrorKind::Interrupted.into()));
        }
        reads.extend(self.blocks.borrow().iter().cloned().map(Ok));
        if let Some(e) = self.error.borrow().clone() {
            reads.push_back(Err(io::Error::other(e)));
        }
        Ok(Box::new(FakeBody(reads)))
    }
}

/// Records every write; fails while `fail` is set.
#[derive(Default)]
pub(crate) struct FakeClipboard {
    pub(crate) writes: RefCell<Vec<String>>,
    pub(crate) fail: Cell<bool>,
}

impl Clipboard for FakeClipboard {
    fn write(&self, text: &str) -> Result<(), PortError> {
        if self.fail.get() {
            return Err(PortError("pasteboard unavailable".to_string()));
        }
        self.writes.borrow_mut().push(text.to_string());
        Ok(())
    }
}

/// Holds every queued job; refuses them while `fail` is set.
#[derive(Default)]
pub(crate) struct FakeQueue {
    pub(crate) jobs: RefCell<Vec<Job>>,
    pub(crate) fail: Cell<bool>,
}

impl JobQueue for FakeQueue {
    fn send(&self, job: Job) -> Result<(), PortError> {
        if self.fail.get() {
            return Err(PortError("the worker stopped".to_string()));
        }
        self.jobs.borrow_mut().push(job);
        Ok(())
    }
}

/// A clock that answers scripted times in turn, repeating the last one; with
/// none scripted it answers 2026-10-26 14:03:09.
#[derive(Default)]
pub(crate) struct FakeClock {
    pub(crate) times: RefCell<VecDeque<LocalTime>>,
}

/// 2026-10-26 at `hour`:`minute`:`second`.
pub(crate) fn at(hour: u32, minute: u32, second: u32) -> LocalTime {
    LocalTime {
        year: 2026,
        month: 10,
        day: 26,
        hour,
        minute,
        second,
    }
}

impl FakeClock {
    /// Answers `times` in turn, then the last one forever.
    pub(crate) fn script(&self, times: &[LocalTime]) {
        *self.times.borrow_mut() = times.iter().copied().collect();
    }
}

impl Clock for FakeClock {
    fn now(&self) -> LocalTime {
        let mut times = self.times.borrow_mut();
        if times.len() > 1 {
            times.pop_front().unwrap_or_else(|| at(14, 3, 9))
        } else {
            times.front().copied().unwrap_or_else(|| at(14, 3, 9))
        }
    }
}

/// Records every encode and decode asked for; fails while `fail` (an
/// encode) or `fail_decode` (a decode) is set. Writes nothing: a test that
/// wants a decode's output puts it at the WAV path itself.
#[derive(Default)]
pub(crate) struct FakeEncoder {
    pub(crate) calls: RefCell<Vec<(String, String)>>,
    pub(crate) fail: Cell<bool>,
    pub(crate) decodes: RefCell<Vec<(String, String)>>,
    pub(crate) fail_decode: Cell<bool>,
}

impl Encoder for FakeEncoder {
    fn to_m4a(&self, wav: &str, m4a: &str) -> Result<(), PortError> {
        self.calls
            .borrow_mut()
            .push((wav.to_string(), m4a.to_string()));
        if self.fail.get() {
            Err(PortError("afconvert is missing".to_string()))
        } else {
            Ok(())
        }
    }

    fn to_wav(&self, m4a: &str, wav: &str) -> Result<(), PortError> {
        self.decodes
            .borrow_mut()
            .push((m4a.to_string(), wav.to_string()));
        if self.fail_decode.get() {
            Err(PortError("afconvert could not decode it".to_string()))
        } else {
            Ok(())
        }
    }
}

/// Answers scripted summaries in turn ("A summary." when none is left) and
/// records every transcript it is given.
#[derive(Default)]
pub(crate) struct FakeSummarizer {
    pub(crate) answers: RefCell<VecDeque<Result<String, String>>>,
    pub(crate) transcripts: RefCell<Vec<String>>,
    pub(crate) models: RefCell<Vec<String>>,
}

impl Summarizer for FakeSummarizer {
    fn summarize(&self, model: &str, transcript: &str) -> Result<String, PortError> {
        self.models.borrow_mut().push(model.to_string());
        self.transcripts.borrow_mut().push(transcript.to_string());
        self.answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok("A summary.".to_string()))
            .map_err(PortError)
    }
}

/// Answers scripted replies in turn (the request's transcript, unchanged,
/// when none is left) and records every `(system, request)` it is given.
/// Notes answer from `notes_answers` in turn ([`NOTES`] when none is left)
/// and record every `(model, system, transcript)` in `notes_calls`.
#[derive(Default)]
pub(crate) struct FakeCleaner {
    pub(crate) answers: RefCell<VecDeque<Result<String, String>>>,
    pub(crate) calls: RefCell<Vec<(String, String)>>,
    pub(crate) models: RefCell<Vec<String>>,
    pub(crate) notes_answers: RefCell<VecDeque<Result<String, String>>>,
    pub(crate) notes_calls: RefCell<Vec<(String, String, String)>>,
}

/// The fake cleaner's notes when no answer is scripted.
pub(crate) const NOTES: &str = "## Summary\nWe met.\n\n## Decisions\n- None.\n";

impl Cleaner for FakeCleaner {
    fn clean(&self, model: &str, system: &str, request: &str) -> Result<cleanup::Reply, PortError> {
        self.models.borrow_mut().push(model.to_string());
        self.calls
            .borrow_mut()
            .push((system.to_string(), request.to_string()));
        self.answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| {
                Ok(request
                    .split_once("\n\nTranscript:\n")
                    .map_or("", |(_, t)| t)
                    .to_string())
            })
            .map(|answer| {
                if answer.starts_with('{')
                    && let Ok(reply) = serde_json::from_str::<cleanup::Reply>(&answer)
                {
                    return reply;
                }
                cleanup::Reply::new(answer)
            })
            .map_err(PortError)
    }

    fn notes(&self, model: &str, system: &str, transcript: &str) -> Result<String, PortError> {
        self.notes_calls.borrow_mut().push((
            model.to_string(),
            system.to_string(),
            transcript.to_string(),
        ));
        self.notes_answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(NOTES.to_string()))
            .map_err(PortError)
    }
}

/// A word list: every word is lowercased on the way in, and an empty list
/// answers `false` for every word.
#[derive(Default)]
pub(crate) struct FakeLexicon {
    pub(crate) words: RefCell<BTreeSet<String>>,
}

impl FakeLexicon {
    /// Replaces the list with `words`, each lowercased.
    pub(crate) fn set(&self, words: &[&str]) {
        let mut set = self.words.borrow_mut();
        set.clear();
        for word in words {
            let _added = set.insert(word.to_lowercase());
        }
    }
}

impl Lexicon for FakeLexicon {
    fn is_word(&self, word: &str) -> bool {
        self.words.borrow().contains(word)
    }
}

/// Every fake, owned together.
#[derive(Default)]
pub(crate) struct World {
    pub(crate) recorder: FakeRecorder,
    pub(crate) transcriber: FakeTranscriber,
    pub(crate) files: FakeFiles,
    pub(crate) clipboard: FakeClipboard,
    pub(crate) queue: FakeQueue,
    pub(crate) downloader: FakeDownloader,
    pub(crate) clock: FakeClock,
    pub(crate) encoder: FakeEncoder,
    pub(crate) summarizer: FakeSummarizer,
    pub(crate) cleaner: FakeCleaner,
    pub(crate) lexicon: FakeLexicon,
    /// The system audio, a meeting's second track.
    pub(crate) system: FakeRecorder,
    /// Every progress report a job made through [`World::run`].
    pub(crate) progress: RefCell<Vec<u64>>,
}

impl World {
    pub(crate) fn ports(&self) -> Ports<'_> {
        Ports::new(
            &self.recorder,
            &self.transcriber,
            &self.files,
            &self.clipboard,
            &self.queue,
            &self.downloader,
        )
    }

    /// [`Self::ports`] with the recording library on.
    pub(crate) fn library_ports(&self) -> Ports<'_> {
        self.ports().with_library(Library {
            clock: &self.clock,
            encoder: &self.encoder,
            summarizer: Some(&self.summarizer),
        })
    }

    /// [`Self::ports`] with the cleanup model.
    pub(crate) fn cleaner_ports(&self) -> Ports<'_> {
        self.ports().with_cleaner(&self.cleaner)
    }

    /// [`Self::library_ports`] with the cleanup model.
    pub(crate) fn library_cleaner_ports(&self) -> Ports<'_> {
        self.library_ports().with_cleaner(&self.cleaner)
    }

    /// [`Self::library_cleaner_ports`] with the system audio, for meetings.
    pub(crate) fn meeting_ports(&self) -> Ports<'_> {
        self.library_cleaner_ports().with_system_audio(&self.system)
    }

    /// [`Self::library_cleaner_ports`] with the word list.
    pub(crate) fn context_ports(&self) -> Ports<'_> {
        self.library_cleaner_ports().with_lexicon(&self.lexicon)
    }

    /// Runs `job` against the fakes, keeping its progress reports.
    pub(crate) fn run(&self, job: &Job) -> Outcome {
        self.run_with(job, &self.ports())
    }

    /// Runs `job` against `ports`, keeping its progress reports.
    pub(crate) fn run_with(&self, job: &Job, ports: &Ports<'_>) -> Outcome {
        job.run(ports, &|bytes| {
            self.progress.borrow_mut().push(bytes);
        })
    }
}
