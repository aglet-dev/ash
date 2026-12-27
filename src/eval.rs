//! Runs a script in JavaScript that starts commands, waits for them and returns
//! what matters.
//!
//! The engine runs on one thread and only computes. Everything slow happens in
//! others, which send a message when they are done.

mod host;
mod names;
mod tools;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::{Captures, Regex};
use rquickjs::context::EvalOptions;
use rquickjs::promise::PromiseState;
use rquickjs::{
    Context, Ctx, Exception, Function, Object, Persistent, Promise, Runtime, Type, Value,
};

use crate::client::receive_until;
use crate::config::Config;
use crate::model::{Error, ErrorCode, exit};
use crate::process::{self, STOP_SIGNALS};
use crate::secrets::{self, Secrets};
use crate::session::Session;
use crate::targets::Place;

pub use host::Command;
use host::{Answer, Failure, Host, Message, Op};
use tools::Scope;

/// The stack of the engine. That of the main thread is several times as large.
const MAX_STACK: usize = 1 << 20;
/// Bytes of the console that are kept.
const MAX_CONSOLE: usize = 16 << 20;
/// Calls shown of the stack of an error.
const MAX_FRAMES: usize = 5;

pub struct Script {
    pub code: String,
    /// Stands for it in the places of errors.
    pub name: String,
    /// Where commands run that name no directory.
    pub place: Place,
    /// Where `ash` was called.
    pub current: PathBuf,
    pub called_at: Instant,
    /// For its commands that go on in the background.
    pub job_timeout: Option<Duration>,
    /// The files and directories that `ash.aed` may change.
    pub edits: Vec<PathBuf>,
    /// Bytes that its values may take.
    pub memory: usize,
}

/// How a script has ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// With this value in JSON, or without any that has such a form.
    Returned(Option<String>),
    Failed(Error),
    /// `ash` was told to stop.
    Signal(i32),
}

impl End {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Returned(_) => 0,
            Self::Failed(error) if error.code == ErrorCode::ScriptTimeout => exit::TIMEOUT,
            Self::Failed(_) => 1,
            Self::Signal(signal) => exit::SIGNAL_BASE + signal,
        }
    }
}

pub struct Outcome {
    pub end: End,
    /// What the script has printed.
    pub console: String,
    /// Whether that was too much to keep.
    pub is_console_cut: bool,
    /// Commands that still ran at the end of the script and were ended, or that
    /// had not started.
    pub stopped: Vec<Command>,
    /// Commands that go on in the background.
    pub left: Vec<Command>,
    /// What there is to say about values that are hidden in all of this.
    pub notes: Vec<String>,
    /// Bytes that its commands have printed.
    pub printed: u64,
}

/// What the functions of the script and the loop around it share.
struct Shared {
    /// Taken out once the script has ended.
    host: Option<Host>,
    console: String,
    is_console_cut: bool,
    waiting: HashMap<Op, Waiting>,
    /// Promises that have failed without anyone who would notice.
    unhandled: Vec<(Persistent<Value<'static>>, Persistent<Value<'static>>)>,
}

/// A promise of the script whose operation has not ended.
struct Waiting {
    resolve: Persistent<Function<'static>>,
    reject: Persistent<Function<'static>>,
    /// To fill in and throw.
    error: Persistent<Object<'static>>,
}

/// Runs the script until it has ended, and then ends what it has left.
pub fn run(script: &Script, session: Session, config: &Config) -> Result<Outcome, Error> {
    let failed = |error| Error::io(format!("cannot start the JavaScript engine: {error}"));
    let current = Place {
        dir: script.current.clone().into(),
        ..script.place.clone()
    };
    let scope = Scope::new(&script.edits, names::in_session(current, &session))?;
    let (sender, messages) = mpsc::channel();
    let signal = Arc::new(AtomicI32::new(0));
    let signals = process::watch_signals(&STOP_SIGNALS, true)
        .map_err(|error| Error::io(format!("cannot watch for signals: {error}")))?;
    process::on_first_signal(signals, {
        let (signal, sender) = (Arc::clone(&signal), sender.clone());
        move |number| {
            signal.store(number, Ordering::SeqCst);
            let _ = sender.send(Message::Signal);
        }
    });

    let runtime = Runtime::new().map_err(failed)?;
    runtime.set_max_stack_size(MAX_STACK);
    runtime.set_memory_limit(script.memory);
    let limits = Limits {
        timeout: config.timeout,
        deadline: config.timeout.map(|timeout| script.called_at + timeout),
        signal,
    };
    runtime.set_interrupt_handler(Some(Box::new({
        let limits = limits.clone();
        move || limits.is_over()
    })));
    let shared = Rc::new(RefCell::new(Shared {
        host: Some(Host::new(
            session,
            script.current.clone(),
            script.place.clone(),
            config.clone(),
            script.job_timeout,
            scope,
            sender,
        )),
        console: String::new(),
        is_console_cut: false,
        waiting: HashMap::new(),
        unhandled: Vec::new(),
    }));
    runtime.set_host_promise_rejection_tracker(Some(Box::new({
        let shared = Rc::clone(&shared);
        move |ctx, promise, reason, is_handled| {
            let mut shared = shared.borrow_mut();
            if !is_handled {
                let promise = Persistent::save(&ctx, promise);
                let reason = Persistent::save(&ctx, reason);
                shared.unhandled.push((promise, reason));
                return;
            }
            shared.unhandled.retain(|(other, _)| {
                let other = other.clone().restore(&ctx);
                other.is_ok_and(|other| other != promise)
            });
        }
    })));
    let context = Context::full(&runtime).map_err(failed)?;
    let end = context.with(|ctx| {
        let engine = Engine {
            ctx,
            script,
            shared: &shared,
            messages: &messages,
            limits: &limits,
        };
        engine.run()
    });

    // This process ends soon, and to clean up a full heap takes time.
    std::mem::forget((context, runtime));
    let host = shared.borrow_mut().host.take();
    let host = host.expect("nobody else takes it");
    let (secrets, printed) = (host.secrets.clone(), host.printed);
    let (stopped, left) = host.end(&messages);
    let mut shared = shared.borrow_mut();
    let outcome = Outcome {
        end,
        console: std::mem::take(&mut shared.console),
        is_console_cut: shared.is_console_cut,
        stopped,
        left,
        notes: secrets.problems().collect(),
        printed,
    };
    Ok(match secrets.is_empty() {
        true => outcome,
        false => without_secrets(outcome, &secrets),
    })
}

/// The script has got every value, but whoever reads its result does not.
fn without_secrets(mut outcome: Outcome, secrets: &Secrets) -> Outcome {
    outcome.end = match outcome.end {
        End::Returned(value) => End::Returned(value.map(|json| secrets.hide_json(&json))),
        End::Failed(error) => {
            let message = secrets.hide(&error.message);
            End::Failed(Error::new(error.code, message))
        }
        End::Signal(signal) => End::Signal(signal),
    };
    outcome.console = secrets.hide(&outcome.console).into_owned();
    for command in outcome.stopped.iter_mut().chain(&mut outcome.left) {
        command.command = secrets.hide(&command.command).into_owned();
    }
    if secrets.was_seen() {
        outcome.notes.push(secrets::note().to_owned());
    }
    outcome
}

/// What can end a script from outside.
#[derive(Clone)]
struct Limits {
    timeout: Option<Duration>,
    deadline: Option<Instant>,
    signal: Arc<AtomicI32>,
}

impl Limits {
    fn is_over(&self) -> bool {
        self.signal.load(Ordering::Relaxed) != 0
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn end(&self) -> Option<End> {
        match self.signal.load(Ordering::SeqCst) {
            0 if self.is_over() => {
                let limit = self.timeout.unwrap_or_default().as_millis() as u64;
                let limit = crate::output::duration(limit);
                let message =
                    format!("the script was ended after {limit}; --timeout sets another limit");
                Some(End::Failed(Error::new(ErrorCode::ScriptTimeout, message)))
            }
            0 => None,
            signal => Some(End::Signal(signal)),
        }
    }
}

/// Before the first line of the script, so that its lines keep their numbers.
const BEFORE: &str = "(async () => {";
const AFTER: &str = "\n})()";

struct Engine<'a, 'js> {
    ctx: Ctx<'js>,
    script: &'a Script,
    shared: &'a Rc<RefCell<Shared>>,
    messages: &'a Receiver<Message>,
    limits: &'a Limits,
}

impl<'js> Engine<'_, 'js> {
    fn run(&self) -> End {
        if let Err(error) = self.prepare() {
            return self.failed(self.caught(error));
        }
        let code = [BEFORE, &self.script.code, AFTER].concat();
        let mut options = EvalOptions::default();
        options.filename = Some(self.script.name.clone());
        let promise: Promise = match self.ctx.eval_with_options(code, options) {
            Ok(promise) => promise,
            Err(error) => {
                let end = self.failed(self.caught(error));
                return with_code(end, ErrorCode::ScriptSyntax, "");
            }
        };
        loop {
            let drained = self.ctx.drain_jobs();
            if let Some(end) = self.limits.end() {
                return end;
            }
            if let Err(error) = drained {
                return self.failed(
                    error
                        .into_value(&self.ctx)
                        .unwrap_or_else(|_| self.undefined()),
                );
            }
            match promise.state() {
                PromiseState::Resolved => return self.returned(&promise),
                PromiseState::Rejected => {
                    let error = promise.result::<Value>().and_then(Result::err);
                    let error = error.map(|error| self.caught(error));
                    return self.failed(error.unwrap_or_else(|| self.undefined()));
                }
                PromiseState::Pending => {}
            }
            if self.shared.borrow().waiting.is_empty() {
                let message = "the script waits for something that never happens: no command runs, \
                               and a promise is not settled";
                return End::Failed(Error::new(ErrorCode::ScriptException, message));
            }
            let message = receive_until(self.messages, self.limits.deadline);
            // Without one, the time is over, which the next round finds out.
            if let Ok(Message::Done(op, result)) = message
                && let Err(error) = self.settle(op, result)
            {
                return self.failed(self.caught(error));
            }
        }
    }

    /// Puts what `ash` offers into the global scope.
    fn prepare(&self) -> rquickjs::Result<()> {
        let shared = Rc::clone(self.shared);
        let call = move |ctx: Ctx<'js>, name: String, args: String, error: Object<'js>| {
            call(&ctx, &shared, &name, &args, error)
        };
        let shared = Rc::clone(self.shared);
        let print = move |line: String| {
            let mut shared = shared.borrow_mut();
            if shared.console.len() + line.len() < MAX_CONSOLE {
                shared.console += &line;
                shared.console.push('\n');
            } else {
                shared.is_console_cut = true;
            }
        };
        let mut options = EvalOptions::default();
        options.filename = Some("ash".to_owned());
        let prelude: Function = self
            .ctx
            .eval_with_options(include_str!("eval/prelude.js"), options)?;
        prelude.call((
            Function::new(self.ctx.clone(), call)?,
            Function::new(self.ctx.clone(), print)?,
        ))
    }

    /// Hands the result of an operation to the script.
    fn settle(&self, op: Op, result: Result<String, Failure>) -> rquickjs::Result<()> {
        let waiting = {
            let mut shared = self.shared.borrow_mut();
            let host = shared.host.as_mut().expect("the script runs");
            host.done(op, &result);
            shared.waiting.remove(&op)
        };
        let Some(waiting) = waiting else {
            return Ok(());
        };
        match result {
            Ok(value) => {
                let value = self.ctx.json_parse(value)?;
                waiting.resolve.restore(&self.ctx)?.call((value,))
            }
            Err(failure) => {
                let error = waiting.error.restore(&self.ctx)?;
                fill_in(&self.ctx, &error, failure)?;
                waiting.reject.restore(&self.ctx)?.call((error,))
            }
        }
    }

    fn returned(&self, promise: &Promise<'js>) -> End {
        let unhandled = self.shared.borrow_mut().unhandled.pop();
        if let Some((_, reason)) = unhandled {
            let reason = reason.restore(&self.ctx);
            let end = self.failed(reason.unwrap_or_else(|_| self.undefined()));
            let problem = "a promise has failed that nobody waited for: ";
            return with_code(end, ErrorCode::ScriptException, problem);
        }
        let value = promise.result::<Value>().and_then(Result::ok);
        let value = value.unwrap_or_else(|| self.undefined());
        if value.is_undefined() || value.is_function() || value.is_symbol() {
            return End::Returned(None);
        }
        let text = self.ctx.json_stringify(value);
        // `toJSON` is a function of the script, which can take long too.
        if let Some(end) = self.limits.end() {
            return end;
        }
        match text.and_then(|text| text.map(|text| text.to_string()).transpose()) {
            Ok(text) => End::Returned(text.map(without_halves)),
            Err(error) => {
                let problem = "what the script returns has no form in JSON: ";
                with_code(
                    self.failed(self.caught(error)),
                    ErrorCode::ScriptResult,
                    problem,
                )
            }
        }
    }

    // ----- Errors -----

    fn undefined(&self) -> Value<'js> {
        Value::new_undefined(self.ctx.clone())
    }

    /// The value that was thrown.
    fn caught(&self, error: rquickjs::Error) -> Value<'js> {
        if error.is_exception() {
            return self.ctx.catch();
        }
        let exception = Exception::from_message(self.ctx.clone(), &error.to_string());
        exception.map_or_else(|_| self.undefined(), |exception| exception.into_value())
    }

    fn failed(&self, thrown: Value<'js>) -> End {
        if let Some(end) = self.limits.end() {
            return end;
        }
        let object = thrown.as_object();
        let text = |key: &str| object.and_then(|object| object.get::<_, String>(key).ok());
        let name = text("name").unwrap_or_default();
        let message = text("message").unwrap_or_default();
        let is_full = name == "InternalError" && message == "out of memory";
        // If there is not even room for the error, it is `null`.
        let is_nothing = matches!(thrown.type_of(), Type::Uninitialized | Type::Null);
        if is_full || is_nothing && !throws_null(&self.script.code) {
            let limit = self.script.memory >> 20;
            let message = format!(
                "the script needs more than {limit} MB for its values; return less, read parts of \
                 a log with ash.log(run, lines), or set ASH_JS_MEM_MB"
            );
            return End::Failed(Error::new(ErrorCode::ScriptMemory, message));
        }
        if !thrown.is_error() {
            let shown = self.ctx.json_stringify(thrown.clone()).ok().flatten();
            let shown = shown.and_then(|text| text.to_string().ok());
            let shown = shown.unwrap_or_else(|| thrown.type_name().to_owned());
            let message = format!("the script has thrown {shown}");
            return End::Failed(Error::new(ErrorCode::ScriptException, message));
        }
        let stack = text("stack").unwrap_or_default();
        let frames = stack.lines().filter_map(|frame| self.frame(frame));
        let frames: String = frames.take(MAX_FRAMES).collect();
        let hint = hint(&message).map_or(String::new(), |hint| format!("\n{hint}"));
        let message = format!("{name}: {message}{frames}{hint}");
        End::Failed(Error::new(ErrorCode::ScriptException, message))
    }

    /// A line of a stack trace, if it is about the script itself.
    fn frame(&self, frame: &str) -> Option<String> {
        let file = &self.script.name;
        let (before, place) = frame.rsplit_once(&format!("{file}:"))?;
        let (line, column) = place.trim_end_matches(')').split_once(':')?;
        let (line, column) = (line.parse::<usize>().ok()?, column.parse::<usize>().ok()?);
        let name = before.trim().trim_end_matches('(');
        let name = name.strip_prefix("at").unwrap_or(name).trim();
        let last = self.script.code.lines().count().max(1);
        let place = match (name, line) {
            // What stands around the script.
            ("<eval>", _) => return None,
            // An open bracket is only missed there.
            (_, line) if line > last => format!("the end, line {last}"),
            (_, 1) => format!("1:{}", column.saturating_sub(BEFORE.len()).max(1)),
            _ => format!("{line}:{column}"),
        };
        Some(match name {
            "" | "<anonymous>" => format!("\n    at {file}:{place}"),
            name => format!("\n    at {name}, {file}:{place}"),
        })
    }
}

/// The same end, if an exception is the cause, with what is known about it.
fn with_code(end: End, code: ErrorCode, problem: &str) -> End {
    match end {
        End::Failed(Error {
            code: ErrorCode::ScriptException,
            message,
        }) => End::Failed(Error::new(code, format!("{problem}{message}"))),
        end => end,
    }
}

/// One of the functions of `ash`.
fn call<'js>(
    ctx: &Ctx<'js>,
    shared: &RefCell<Shared>,
    name: &str,
    args: &str,
    error: Object<'js>,
) -> rquickjs::Result<Value<'js>> {
    let answer = {
        let mut shared = shared.borrow_mut();
        let host = shared.host.as_mut().expect("the script runs");
        host.call(name, args)
    };
    match answer {
        Ok(Answer::Now(value)) => ctx.json_parse(value),
        Ok(Answer::Later(op)) => {
            let (promise, resolve, reject) = Promise::new(ctx)?;
            let waiting = Waiting {
                resolve: Persistent::save(ctx, resolve),
                reject: Persistent::save(ctx, reject),
                error: Persistent::save(ctx, error),
            };
            shared.borrow_mut().waiting.insert(op, waiting);
            Ok(promise.into_value())
        }
        Err(failure) => {
            fill_in(ctx, &error, failure)?;
            Err(ctx.throw(error.into_value()))
        }
    }
}

fn fill_in<'js>(ctx: &Ctx<'js>, error: &Object<'js>, failure: Failure) -> rquickjs::Result<()> {
    error.set("message", failure.message)?;
    error.set("code", failure.code)?;
    if let Some(data) = failure.data {
        error.set("data", ctx.json_parse(data)?)?;
    }
    if let Some(log) = failure.log {
        error.set("logPath", log.to_string_lossy().into_owned())?;
    }
    Ok(())
}

/// JSON without halves of characters, which many parsers refuse.
fn without_halves(json: String) -> String {
    if !json.contains("\\ud") {
        return json;
    }
    // A backslash that stands for itself is passed over with the first part.
    static HALF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\\\|\\ud[0-9a-f]{3}").expect("the pattern is valid"));
    let replace = |found: &Captures| match &found[0] {
        r"\\" => r"\\",
        _ => r"\ufffd",
    };
    HALF.replace_all(&json, replace).into_owned()
}

/// Whether the script may throw `null` by itself.
fn throws_null(code: &str) -> bool {
    let words = |text: &str| text.split_whitespace().collect::<String>();
    let code = words(code);
    ["thrownull", "reject(null"]
        .iter()
        .any(|text| code.contains(text))
}

/// What to write instead of what other engines have.
fn hint(message: &str) -> Option<&'static str> {
    let name = message.strip_suffix(" is not defined")?;
    Some(match name.trim_matches('\'') {
        "setTimeout" | "setInterval" | "sleep" => {
            "there are no timers; to wait: await ash.run(['sleep', '1'])"
        }
        "require" | "process" | "fetch" | "fs" | "Bun" | "Deno" | "Buffer" | "child_process" => {
            "a script only has ash.run and the like, and the JavaScript language itself; to read a \
             file: (await ash.run(['cat', 'FILE'])).stdout"
        }
        _ => return None,
    })
}
