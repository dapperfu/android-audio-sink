//! The virtual devices: the output the phone plays, and the input its
//! microphone feeds.
//!
//! The output is a PulseAudio `module-null-sink`. Linux Mint 22 runs PipeWire,
//! whose `pipewire-pulse` server implements the same module, so this works on
//! both sound servers. Whatever applications play into the sink is read back
//! from its `.monitor` source.
//!
//! The input is a `module-remap-source` on the monitor of a second null sink,
//! the feed. Audio played into the feed comes out of the source, which
//! applications see as a microphone. Both sound servers implement this module
//! too.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use libpulse_binding as pulse;
use libpulse_simple_binding::Simple;
use log::{info, warn};
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet as ContextFlags, State as ContextState};
use pulse::def::{BufferAttr, INVALID_INDEX};
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation::{Operation, State as OperationState};
use pulse::proplist::{Proplist, properties};
use pulse::sample::{Format, Spec};
use pulse::stream::Direction;

pub const APP_NAME: &str = "Android Audio Sink";

/// A control connection to the sound server, driven synchronously.
struct Control {
    // Declared before `mainloop` so the context is dropped first.
    context: Context,
    mainloop: Mainloop,
}

impl Control {
    fn connect() -> Result<Self> {
        let mut proplist = Proplist::new().ok_or_else(|| anyhow!("allocating a proplist"))?;
        proplist
            .set_str(properties::APPLICATION_NAME, APP_NAME)
            .map_err(|()| anyhow!("setting the application name"))?;
        let mainloop =
            Mainloop::new().ok_or_else(|| anyhow!("creating the PulseAudio mainloop"))?;
        let mut context = Context::new_with_proplist(&mainloop, APP_NAME, &proplist)
            .ok_or_else(|| anyhow!("creating the PulseAudio context"))?;
        context
            .connect(None, ContextFlags::NOFLAGS, None)
            .map_err(|e| anyhow!("connecting to the sound server: {e}"))?;

        let mut control = Self { context, mainloop };
        loop {
            control.iterate()?;
            match control.context.get_state() {
                ContextState::Ready => return Ok(control),
                ContextState::Failed | ContextState::Terminated => bail!(
                    "could not connect to the sound server; is PipeWire (pipewire-pulse) \
                     or PulseAudio running for this user?"
                ),
                _ => {}
            }
        }
    }

    fn iterate(&mut self) -> Result<()> {
        match self.mainloop.iterate(true) {
            IterateResult::Success(_) => Ok(()),
            IterateResult::Quit(_) => bail!("the PulseAudio mainloop quit"),
            IterateResult::Err(e) => bail!("talking to the sound server: {e}"),
        }
    }

    fn wait<C: ?Sized>(&mut self, op: Operation<C>) -> Result<()> {
        loop {
            match op.get_state() {
                OperationState::Running => self.iterate()?,
                OperationState::Done => return Ok(()),
                OperationState::Cancelled => {
                    bail!(
                        "the sound server cancelled the request: {}",
                        self.context.errno()
                    )
                }
            }
        }
    }

    /// Indexes of loaded `module` instances that were given `argument`, for
    /// example `sink_name=android_audio_sink`.
    fn modules(&mut self, module: &str, argument: &str) -> Result<Vec<u32>> {
        let (module, argument) = (module.to_owned(), argument.to_owned());
        let found = Rc::new(RefCell::new(Vec::new()));
        let op = {
            let found = Rc::clone(&found);
            self.context.introspect().get_module_info_list(move |item| {
                if let ListResult::Item(info) = item {
                    let is_module = info.name.as_deref() == Some(module.as_str());
                    let is_ours = info
                        .argument
                        .as_deref()
                        .is_some_and(|args| args.split_whitespace().any(|arg| arg == argument));
                    if is_module && is_ours {
                        found.borrow_mut().push(info.index);
                    }
                }
            })
        };
        self.wait(op)?;
        Ok(found.take())
    }

    fn load_module(&mut self, name: &str, args: &str) -> Result<u32> {
        let index = Rc::new(Cell::new(INVALID_INDEX));
        let op = {
            let index = Rc::clone(&index);
            self.context
                .introspect()
                .load_module(name, args, move |i| index.set(i))
        };
        self.wait(op)?;
        let index = index.get();
        if index == INVALID_INDEX {
            bail!(
                "the sound server refused to load {name}: {}",
                self.context.errno()
            );
        }
        Ok(index)
    }

    fn unload_module(&mut self, index: u32) -> Result<()> {
        let ok = Rc::new(Cell::new(false));
        let op = {
            let ok = Rc::clone(&ok);
            self.context
                .introspect()
                .unload_module(index, move |success| ok.set(success))
        };
        self.wait(op)?;
        if !ok.get() {
            bail!("could not unload module {index}: {}", self.context.errno());
        }
        Ok(())
    }

    fn default_sink(&mut self) -> Result<Option<String>> {
        let name = Rc::new(RefCell::new(None));
        let op = {
            let name = Rc::clone(&name);
            self.context.introspect().get_server_info(move |info| {
                *name.borrow_mut() = info.default_sink_name.as_deref().map(str::to_owned);
            })
        };
        self.wait(op)?;
        Ok(name.take())
    }

    fn set_default_sink(&mut self, sink_name: &str) -> Result<()> {
        let ok = Rc::new(Cell::new(false));
        let op = {
            let ok = Rc::clone(&ok);
            self.context
                .set_default_sink(sink_name, move |success| ok.set(success))
        };
        self.wait(op)?;
        if !ok.get() {
            bail!(
                "could not make {sink_name} the default output: {}",
                self.context.errno()
            );
        }
        Ok(())
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

/// A sink that exists for as long as this value lives. Dropping it puts the
/// previous default output back and removes the sink.
pub struct VirtualSink {
    control: Control,
    module: u32,
    name: String,
    made_default: bool,
    previous_default: Option<String>,
}

impl VirtualSink {
    pub fn create(
        name: &str,
        description: &str,
        rate: u32,
        channels: u8,
        make_default: bool,
    ) -> Result<Self> {
        check_device_name(name)?;
        let mut control = Control::connect()?;

        // After a crash the default can still name our old sink. The output
        // that was default before it was saved when that run switched over.
        let current_default = control.default_sink()?;
        let left_as_default = current_default.as_deref() == Some(name);
        let previous_default = match current_default {
            Some(current) if !left_as_default => Some(current),
            _ => saved_default::load(name),
        };

        // A crashed or killed earlier run can leave its sink behind.
        for stale in control.modules("module-null-sink", &format!("sink_name={name}"))? {
            warn!("Removing the \"{name}\" sink left over from an earlier run");
            control.unload_module(stale)?;
        }

        let args = null_sink_args(name, description, rate, channels);
        let module = control
            .load_module("module-null-sink", &args)
            .context("creating the virtual sink")?;
        let mut sink = Self {
            control,
            module,
            name: name.to_owned(),
            made_default: false,
            previous_default,
        };

        if make_default {
            if let Some(previous) = &sink.previous_default {
                saved_default::store(name, previous);
            }
            sink.control.set_default_sink(name)?;
            sink.made_default = true;
        } else if left_as_default {
            if let Some(previous) = &sink.previous_default {
                sink.control.set_default_sink(previous)?;
            }
            saved_default::clear(name);
        }
        Ok(sink)
    }

    /// The source that carries everything played into the sink.
    pub fn monitor_source(&self) -> String {
        format!("{}.monitor", self.name)
    }

    pub fn is_default(&self) -> bool {
        self.made_default
    }
}

impl Drop for VirtualSink {
    fn drop(&mut self) {
        if self.made_default {
            if let Some(previous) = &self.previous_default {
                // Leave the default alone if the user picked another output meanwhile.
                match self.control.default_sink() {
                    Ok(Some(current)) if current == self.name => {
                        if let Err(e) = self.control.set_default_sink(previous) {
                            warn!("Could not restore the default output {previous}: {e:#}");
                        }
                    }
                    Ok(_) => {}
                    Err(e) => warn!("Could not read the default output: {e:#}"),
                }
            }
            saved_default::clear(&self.name);
        }
        match self.control.unload_module(self.module) {
            Ok(()) => info!("Removed the \"{}\" sink", self.name),
            Err(e) => warn!("Could not remove the \"{}\" sink: {e:#}", self.name),
        }
    }
}

/// A microphone input that exists for as long as this value lives: a source
/// that carries whatever is played into its feed sink. With nothing playing,
/// it carries silence, so applications can keep it selected.
pub struct VirtualSource {
    control: Control,
    feed_module: u32,
    source_module: u32,
    name: String,
}

impl VirtualSource {
    pub fn create(name: &str, description: &str, rate: u32, channels: u8) -> Result<Self> {
        check_device_name(name)?;
        let feed = feed_sink_name(name);
        let mut control = Control::connect()?;

        // A crashed or killed earlier run can leave both modules behind. The
        // source reads from the feed, so it goes first.
        for stale in control.modules("module-remap-source", &format!("source_name={name}"))? {
            warn!("Removing the \"{name}\" source left over from an earlier run");
            control.unload_module(stale)?;
        }
        for stale in control.modules("module-null-sink", &format!("sink_name={feed}"))? {
            warn!("Removing the \"{feed}\" sink left over from an earlier run");
            control.unload_module(stale)?;
        }

        let feed_args = null_sink_args(&feed, &format!("{description} feed"), rate, channels);
        let feed_module = control
            .load_module("module-null-sink", &feed_args)
            .context("creating the microphone's feed sink")?;
        let source_args = remap_source_args(name, description, &feed, channels);
        let source_module = match control.load_module("module-remap-source", &source_args) {
            Ok(index) => index,
            Err(e) => {
                let _ = control.unload_module(feed_module);
                return Err(e.context("creating the microphone source"));
            }
        };
        Ok(Self {
            control,
            feed_module,
            source_module,
            name: name.to_owned(),
        })
    }

    /// The sink to play the phone's microphone into.
    pub fn feed_sink(&self) -> String {
        feed_sink_name(&self.name)
    }
}

impl Drop for VirtualSource {
    fn drop(&mut self) {
        for (module, what) in [
            (self.source_module, "source"),
            (self.feed_module, "feed sink"),
        ] {
            if let Err(e) = self.control.unload_module(module) {
                warn!("Could not remove the \"{}\" {what}: {e:#}", self.name);
            }
        }
        info!("Removed the \"{}\" source", self.name);
    }
}

fn feed_sink_name(source_name: &str) -> String {
    format!("{source_name}_feed")
}

/// Remembers the default output we replaced, in `$XDG_RUNTIME_DIR`, so a run
/// after a crash can still put it back. The directory is per user and is
/// emptied at logout, like the sound server's own state.
mod saved_default {
    use std::fs;
    use std::path::PathBuf;

    use log::warn;

    fn path(sink_name: &str) -> Option<PathBuf> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
        Some(PathBuf::from(dir).join(format!("{sink_name}.previous-default")))
    }

    pub fn load(sink_name: &str) -> Option<String> {
        let saved = fs::read_to_string(path(sink_name)?).ok()?;
        let saved = saved.trim();
        (!saved.is_empty()).then(|| saved.to_owned())
    }

    pub fn store(sink_name: &str, previous: &str) {
        let Some(path) = path(sink_name) else { return };
        if let Err(e) = fs::write(&path, previous) {
            warn!(
                "Could not save the previous default output to {}: {e}",
                path.display()
            );
        }
    }

    pub fn clear(sink_name: &str) {
        if let Some(path) = path(sink_name) {
            let _ = fs::remove_file(path);
        }
    }
}

/// A record stream on a source that yields fixed-size blocks of S16LE audio.
pub struct Capture {
    stream: Simple,
    block_bytes: usize,
}

impl Capture {
    pub fn open(source: &str, rate: u32, channels: u8, block_ms: u32) -> Result<Self> {
        let spec = Spec {
            format: Format::S16le,
            rate,
            channels,
        };
        if !spec.is_valid() {
            bail!("unsupported audio format: {rate} Hz, {channels} channels");
        }
        let frames = (u64::from(rate) * u64::from(block_ms) / 1000).max(1) as usize;
        let block_bytes = frames * spec.frame_size();
        // fragsize sets how much audio the server batches per read, which
        // keeps capture latency close to one block.
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: block_bytes as u32,
        };
        let stream = Simple::new(
            None,
            APP_NAME,
            Direction::Record,
            Some(source),
            "Stream to Android",
            &spec,
            None,
            Some(&attr),
        )
        .map_err(|e| anyhow!("recording from {source}: {e}"))?;
        Ok(Self {
            stream,
            block_bytes,
        })
    }

    pub fn block_bytes(&self) -> usize {
        self.block_bytes
    }

    /// Blocks until `buf` is full of audio.
    pub fn read(&self, buf: &mut [u8]) -> Result<()> {
        self.stream
            .read(buf)
            .map_err(|e| anyhow!("reading audio from the sink: {e}"))
    }
}

fn check_device_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !valid {
        bail!("device name {name:?} may only contain letters, digits, '_', '-' and '.'");
    }
    Ok(())
}

/// A description without the characters that would break the module
/// arguments' quoting.
fn quotable(description: &str) -> String {
    description
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect()
}

/// Module arguments for `module-null-sink`. The quoting form is the one both
/// PulseAudio and pipewire-pulse parse correctly for descriptions with spaces.
fn null_sink_args(name: &str, description: &str, rate: u32, channels: u8) -> String {
    let description = quotable(description);
    format!(
        "sink_name={name} rate={rate} channels={channels} \
         sink_properties='device.description=\"{description}\"'"
    )
}

/// Module arguments for a `module-remap-source` that carries the monitor of
/// `feed` unchanged, quoted like [`null_sink_args`].
fn remap_source_args(name: &str, description: &str, feed: &str, channels: u8) -> String {
    let description = quotable(description);
    format!(
        "source_name={name} master={feed}.monitor channels={channels} \
         source_properties='device.description=\"{description}\" \
         device.icon_name=\"audio-input-microphone\"'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_restricted() {
        assert!(check_device_name("android_audio_sink").is_ok());
        assert!(check_device_name("").is_err());
        assert!(check_device_name("has space").is_err());
        assert!(check_device_name("quote'").is_err());
    }

    #[test]
    fn description_quotes_are_stripped() {
        assert_eq!(
            null_sink_args("s", "My \"Phone's\" Sink", 48000, 2),
            "sink_name=s rate=48000 channels=2 sink_properties='device.description=\"My Phones Sink\"'"
        );
    }

    #[test]
    fn source_reads_the_feed_monitor() {
        assert_eq!(feed_sink_name("mic"), "mic_feed");
        assert_eq!(
            remap_source_args("mic", "Phone \"Mic\"", "mic_feed", 1),
            "source_name=mic master=mic_feed.monitor channels=1 \
             source_properties='device.description=\"Phone Mic\" \
             device.icon_name=\"audio-input-microphone\"'"
        );
    }
}
