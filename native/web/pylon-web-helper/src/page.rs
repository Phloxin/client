//! A page's own process: the object its script talks to the client through, and how messages cross
//! between that process and the helper.
//!
//! Only the main frame of a page of ours gets the object. The frames inside, a bundle's and a
//! video's, are other origins and cannot reach into it. The helper checks each message's frame
//! again (`surface`): this side runs where the page runs.

use cef::*;
use pylon_web_ipc::{MAX_MESSAGE, SHELL_ORIGIN, pack, unpack};

use crate::{confined, text};

/// The name of the object in the page. `post(json, buffer)` sends, and `onMessage(json, buffer)`,
/// when the page has set it, is called with what comes.
const OBJECT: &str = "pylonHost";
/// A message between a page's script and the client, packed.
pub const POST: &str = "post";
/// What a frame's process says first: its number.
pub const HERE: &str = "here";
/// Whether what has the focus in a frame now takes text.
pub const FIELD: &str = "field";

/// Messages up to this size travel inside; larger ones in memory of their own.
const INSIDE: usize = 64 * 1024;
/// Room for the envelope on the control channel.
const MOST: usize = MAX_MESSAGE - 1024;

/// A message named `POST` that carries `data`.
pub fn message(data: &[u8]) -> Option<ProcessMessage> {
    if data.len() <= INSIDE {
        let message = process_message_create(Some(&text(POST)))?;
        let mut value = binary_value_create(Some(data))?;
        message.argument_list()?.set_binary(0, Some(&mut value));
        return Some(message);
    }
    let builder = shared_process_message_builder_create(Some(&text(POST)), data.len())?;
    if builder.memory().is_null() || builder.size() < data.len() {
        return None;
    }
    // SAFETY: the memory is new, at least this long, and nobody else's until it is built.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), builder.memory().cast(), data.len()) };
    builder.build()
}

/// What a message made by `message` carries. None for anything else, and for more than a message may
/// have.
pub fn data(message: &ProcessMessage) -> Option<Vec<u8>> {
    if let Some(region) = message.shared_memory_region() {
        if region.memory().is_null() || region.size() > MOST {
            return None;
        }
        let mut data = Vec::with_capacity(region.size());
        // SAFETY: the region is valid for its size while `region` lives. It is copied from a raw
        // pointer, as the process that made it may write to it still.
        unsafe {
            std::ptr::copy_nonoverlapping(region.memory().cast(), data.as_mut_ptr(), region.size());
            data.set_len(region.size());
        }
        return Some(data);
    }
    let value = message.argument_list()?.binary(0)?;
    let size = value.size();
    if size > MOST {
        return None;
    }
    let mut data = vec![0; size];
    let copied = value.data(Some(&mut data), 0);
    (copied == size).then_some(data)
}

wrap_v8_handler! {
    struct Post {}

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            exception: Option<&mut CefString>,
        ) -> i32 {
            if post(arguments.unwrap_or_default()).is_none()
                && let Some(exception) = exception
            {
                // Set in place: another string put here would stay on this side.
                exception.try_set("the message could not be sent");
            }
            1
        }
    }
}

fn post(arguments: &[Option<V8Value>]) -> Option<()> {
    let json = arguments.first()?.as_ref()?;
    if json.is_string() != 1 {
        return None;
    }
    let json = CefString::from(&json.string_value()).to_string();
    let bytes = match arguments.get(1).and_then(Option::as_ref) {
        Some(value) if value.is_array_buffer() == 1 => {
            let len = value.array_buffer_byte_length();
            let start = value.array_buffer_data().cast::<u8>().cast_const();
            Some(if len == 0 || start.is_null() {
                &[][..]
            } else {
                // SAFETY: the buffer is valid for its length, and this is the thread the page's
                // script runs on, so nothing changes it before `pack` has copied it.
                unsafe { std::slice::from_raw_parts(start, len) }
            })
        }
        Some(value) if value.is_undefined() == 1 || value.is_null() == 1 => None,
        Some(_) => return None,
        None => None,
    };
    if json.len() + bytes.map_or(0, <[u8]>::len) + 5 > MOST {
        return None;
    }
    let mut message = message(&pack(&json, bytes))?;
    let frame = v8_context_get_current_context()?.frame()?;
    frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
    Some(())
}

/// Whether a frame is the main one of a page of ours.
pub fn is_shell(frame: &Frame) -> bool {
    let url = CefString::from(&frame.url()).to_string();
    let number = url
        .strip_prefix(SHELL_ORIGIN)
        .and_then(|rest| rest.strip_prefix('/'));
    frame.is_main() == 1
        && number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

wrap_render_process_handler! {
    pub struct PageSide {}

    impl RenderProcessHandler {
        fn on_web_kit_initialized(&self) {
            confined::mark_page_process();
        }

        fn on_context_created(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let (Some(frame), Some(context)) = (frame, context) else {
                return;
            };
            if let Some(mut here) = process_message_create(Some(&text(HERE))) {
                if let Some(arguments) = here.argument_list() {
                    arguments.set_int(0, std::process::id() as i32);
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut here));
            }
            if is_shell(frame) || cfg!(feature = "bridge-everywhere") {
                give_object(context);
            }
        }

        fn on_focused_node_changed(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            node: Option<&mut Domnode>,
        ) {
            let field = node.is_some_and(|node| node.is_editable() == 1);
            if let (Some(frame), Some(mut message)) =
                (frame, process_message_create(Some(&text(FIELD))))
            {
                if let Some(arguments) = message.argument_list() {
                    arguments.set_bool(0, field.into());
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            }
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> i32 {
            if let (Some(frame), Some(message)) = (frame, message)
                && is_shell(frame)
            {
                receive(frame, message);
            }
            1
        }
    }
}

fn give_object(context: &V8Context) -> Option<()> {
    let mut object = v8_value_create_object(None, None)?;
    let mut post = v8_value_create_function(Some(&text("post")), Some(&mut Post::new()))?;
    object.set_value_bykey(Some(&text("post")), Some(&mut post), Default::default());
    context
        .global()?
        .set_value_bykey(Some(&text(OBJECT)), Some(&mut object), Default::default());
    Some(())
}

/// Calls the page's listener. Without one the message is lost: the client sends none before the page
/// has spoken.
fn receive(frame: &Frame, message: &ProcessMessage) -> Option<()> {
    let data = data(message)?;
    let (json, bytes) = unpack(&data)?;
    let context = frame.v8_context()?;
    if context.enter() != 1 {
        return None;
    }
    let called = (|| {
        let object = context.global()?.value_bykey(Some(&text(OBJECT)))?;
        let listener = object.value_bykey(Some(&text("onMessage")))?;
        if listener.is_function() != 1 {
            return None;
        }
        let json = v8_value_create_string(Some(&text(json)));
        let bytes = match bytes {
            // The engine copies it and writes nothing through the pointer.
            Some(bytes) => {
                v8_value_create_array_buffer_with_copy(bytes.as_ptr().cast_mut(), bytes.len())
            }
            None => v8_value_create_undefined(),
        };
        listener.execute_function(None, Some(&[json, bytes]))?;
        Some(())
    })();
    context.exit();
    called
}
