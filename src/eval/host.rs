//! What a script can do outside of itself: the functions of the object `ash`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::names;
use super::tools::{Scope, Tool};
use crate::background::{self, Beginning, Launched, NewJob, Ready};
use crate::capture::{Mode, stream_log};
use crate::client::{Connection, Remote, Takes};
use crate::cmdline::{Kind, Problem, Script};
use crate::config::{Config, DEFAULT_READY_WAIT, Overrides};
use crate::env_file;
use crate::errors::{self, Errors, FailedTest, Found};
use crate::fold;
use crate::http::Url;
use crate::jobs::{self, Run};
use crate::model::{Error, ErrorCode};
use crate::output::Target;
use crate::protocol::Status;
use crate::record::Record;
use crate::results;
use crate::secrets::Secrets;
use crate::session::{Id, Session};
use crate::supervisor::STOP_GRACE;
use crate::targets::{Place, place_of};
use crate::text::Text;

/// Bytes that a script gets of each stream. What came before is in the log.
const MAX_STREAM: u64 = 1 << 20;
/// Bytes of the log of a command that has not failed.
const MAX_LOOKED_THROUGH: u64 = 16 << 20;
/// Reasons that a script gets of one command.
const MAX_REASONS: usize = 100;
/// The supervisors need no longer to end everything.
const LAST_WAIT: Duration = Duration::from_secs(5);

/// Something that the script waits for.
pub type Op = u64;

pub enum Message {
    /// An operation has ended, with its value as JSON.
    Done(Op, Result<String, Failure>),
    /// `ash` was told to stop.
    Signal,
}

/// What an exception tells the script.
#[derive(Debug)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub log: Option<PathBuf>,
    /// More about it, as JSON.
    pub data: Option<String>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self {
            code: error.code.name(),
            message: error.message,
            log: None,
            data: None,
        }
    }
}

/// An answer that is there at once, or the operation that will have it.
pub enum Answer {
    Now(String),
    Later(Op),
}

/// A command that did not end by itself, or that goes on after the script.
#[derive(Debug, Clone, Serialize)]
pub struct Command {
    /// `None` if it had not started yet.
    pub run: Option<u64>,
    /// The name of a job in the background.
    pub job: Option<String>,
    pub dir: String,
    pub command: String,
}

impl Command {
    fn of(run: Option<u64>, job: Option<&str>, place: &Place, script: &Script) -> Self {
        Self {
            run,
            job: job.map(str::to_owned),
            dir: place.dir.shown().into_owned(),
            command: script.source(),
        }
    }
}

/// A command that waits for its turn.
struct Queued {
    op: Op,
    run: Run,
    config: Config,
    input: Option<String>,
    /// If its answer is a value.
    tool: Option<Tool>,
}

struct Running {
    remote: Remote,
    command: Command,
}

/// A job of `ash.start` that ends with the script.
struct Service {
    connection: Connection,
    command: Command,
}

pub struct Host {
    session: Session,
    /// Where `ash` was called.
    current: PathBuf,
    /// Where commands run that name no directory.
    place: Place,
    config: Config,
    /// For a command that may outlive the script.
    job_timeout: Option<Duration>,
    /// What `ash.aed` may change.
    scope: Arc<Scope>,
    messages: Sender<Message>,
    last_op: Op,
    queue: VecDeque<Queued>,
    running: BTreeMap<Op, Running>,
    services: Vec<Service>,
    /// What goes on after the script.
    left: Vec<Command>,
    /// The script gets the output of its commands as it is, but nobody else.
    pub secrets: Secrets,
    /// Bytes that its commands have printed.
    pub printed: u64,
}

// ----- What the script gives and gets -----

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct RunOptions {
    input: Option<String>,
    slot: Option<String>,
    cwd: Option<String>,
    env: Option<BTreeMap<String, Value>>,
    env_file: Option<Paths>,
    timeout_ms: Option<f64>,
    detach_after_ms: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct StartOptions {
    input: Option<String>,
    slot: Option<String>,
    cwd: Option<String>,
    env: Option<BTreeMap<String, Value>>,
    env_file: Option<Paths>,
    wait_port: Option<u16>,
    wait_http: Option<Url>,
    wait_pattern: Option<String>,
    wait_timeout_ms: Option<f64>,
    keep: Option<bool>,
}

/// A file, or an array of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum Paths {
    One(String),
    Several(Vec<String>),
}

/// Of `ash.ard` and `ash.aed`. Their own options belong to the command.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct ToolOptions {
    input: Option<String>,
    slot: Option<String>,
    cwd: Option<String>,
    timeout_ms: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct WaitOptions {
    timeout_ms: Option<f64>,
}

/// What `ash.run` and `ash.wait` return.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunValue {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    /// The first lines that are recognised as errors.
    errors: Vec<Found>,
    /// How many more there are.
    more_errors: usize,
    /// All of them, also those that `errors` has no room for.
    failed_tests: Vec<FailedTest>,
    /// Why tests of Gradle and Maven have failed, if only a result file says it.
    reasons: Vec<ReasonValue>,
    status: Status,
    signal: Option<String>,
    duration_ms: u64,
    /// Whether the beginning of a stream is missing.
    truncated: bool,
    slot: Option<String>,
    dir: String,
    run: u64,
    job_id: Option<String>,
    log_path: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

/// `text` has all of it, line by line.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReasonValue {
    test: String,
    /// `None` if the log does not name the test.
    log_line: Option<usize>,
    text: String,
}

/// What `ash.start`, `ash.stop` and `ash.status` return.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobValue {
    name: Option<String>,
    run: u64,
    pid: Option<u32>,
    status: Status,
    code: Option<i32>,
    slot: Option<String>,
    dir: String,
    command: String,
    duration_ms: u64,
    log_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SlotValue {
    name: String,
    dir: String,
    env_names: Vec<String>,
    env_files: Vec<String>,
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("it serializes to JSON")
}

/// The arguments of one call.
struct Args {
    /// Such as `ash.run`.
    function: String,
    values: VecDeque<Value>,
}

impl Args {
    fn wrong(&self, problem: &str) -> Failure {
        Error::usage(format!("{}: {problem}", self.function)).into()
    }

    /// The next one. One that was not given is `null`.
    fn next(&mut self) -> Value {
        self.values.pop_front().unwrap_or_default()
    }

    fn options<T: DeserializeOwned + Default>(&mut self) -> Result<T, Failure> {
        match self.next() {
            Value::Null => Ok(T::default()),
            value @ Value::Object(_) => serde_json::from_value(value)
                .map_err(|error| self.wrong(&format!("the options are wrong: {error}"))),
            _ => Err(self.wrong("the options have to be an object")),
        }
    }

    /// The command: an array for a program with its arguments, a string for a
    /// command line, and `{ shell: TEXT }`.
    fn command(&mut self) -> Result<Script, Failure> {
        let forms = "a command is an array such as ['git', 'status'], a string with a command \
                     line, or { shell: 'TEXT' }";
        match self.next() {
            Value::String(line) => Script::parse(&line).map_err(|problem| {
                let message = format!("{}: {}", self.function, explain(&problem, &line));
                Error::new(ErrorCode::UnsupportedSyntax, message).into()
            }),
            Value::Array(words) => {
                let words = words.iter().map(plain).collect::<Option<Vec<_>>>();
                let words = words.ok_or_else(|| self.wrong(forms))?;
                Script::from_argv(&words).ok_or_else(|| self.wrong(forms))
            }
            Value::Object(object) => match (object.get("shell"), object.len()) {
                (Some(Value::String(text)), 1) => Ok(Script::from_shell(&text.as_str().into())),
                _ => Err(self.wrong(forms)),
            },
            _ => Err(self.wrong(forms)),
        }
    }

    /// The arguments of `ard` or `aed`: an array, or a string with a part of a
    /// command line.
    fn words(&mut self, example: &str) -> Result<Vec<Text>, Failure> {
        let function = &self.function;
        let form = format!("the first argument is an array, such as {function}({example})");
        match self.values.pop_front().unwrap_or_default() {
            Value::Array(words) => {
                let words = words.iter().map(plain).collect::<Option<Vec<_>>>();
                words.ok_or_else(|| self.wrong(&form))
            }
            Value::String(line) => {
                let script = Script::parse(&format!("tool {line}")).ok();
                let steps = script.map(|script| script.steps).unwrap_or_default();
                match &steps[..] {
                    [step]
                        if let [command] = &step.commands[..]
                            && command.redirects.is_empty() =>
                    {
                        Ok(command.argv[1..].to_vec())
                    }
                    _ => Err(self.wrong(&form)),
                }
            }
            _ => Err(self.wrong(&form)),
        }
    }

    /// A job by its name or number.
    fn job(&mut self) -> Result<Id, Failure> {
        let text = match self.next() {
            Value::String(text) => text,
            Value::Number(number) => number.to_string(),
            _ => return Err(self.wrong("give the name or the number of a job")),
        };
        Id::parse(&text).map_err(|problem| self.wrong(&problem))
    }

    fn millis(&self, name: &str, given: Option<f64>) -> Result<Option<Duration>, Failure> {
        let parse = |millis: f64| {
            let time = Duration::try_from_secs_f64(millis / 1000.0);
            // A century always fits in a point of time.
            let time = time.ok().filter(|time| time.as_secs() < 100 * 365 * 86_400);
            time.ok_or_else(|| self.wrong(&format!("{name} has to be a number of milliseconds")))
        };
        given.map(parse).transpose()
    }

    /// Nobody should think that something counts which does not.
    fn end(&mut self) -> Result<(), Failure> {
        match self.values.iter().all(Value::is_null) {
            true => Ok(()),
            false => Err(self.wrong("there are too many arguments")),
        }
    }
}

/// Text as a program gets it. Numbers are often given without quotes.
fn plain(value: &Value) -> Option<Text> {
    match value {
        Value::String(text) => Some(text.as_str().into()),
        Value::Number(number) => Some(number.to_string().as_str().into()),
        Value::Bool(value) => Some(value.to_string().as_str().into()),
        _ => None,
    }
}

/// What to write instead of a command line that `ash` does not take.
fn explain(problem: &Problem, line: &str) -> String {
    let quoted = |text: &str| serde_json::to_string(text).expect("text serializes");
    let instead = match &problem.kind {
        Kind::Malformed => return problem.to_string(),
        Kind::Unsupported if problem.found == "&" => {
            "ash.start(NAME, COMMAND) runs a command in the background".to_owned()
        }
        Kind::Unsupported => format!("a shell can run it: {{ shell: {} }}", quoted(line)),
        Kind::ChangeDirectory { dir, rest } => {
            format!("use: ash.run({}, {{ cwd: {} }})", quoted(rest), quoted(dir))
        }
    };
    format!("{problem}\n{instead}")
}

// ----- The functions -----

impl Host {
    pub fn new(
        session: Session,
        current: PathBuf,
        place: Place,
        config: Config,
        job_timeout: Option<Duration>,
        scope: Scope,
        messages: Sender<Message>,
    ) -> Self {
        Self {
            session,
            current,
            secrets: Secrets::of(&place),
            printed: 0,
            place,
            config,
            job_timeout,
            scope: Arc::new(scope),
            messages,
            last_op: 0,
            queue: VecDeque::new(),
            running: BTreeMap::new(),
            services: Vec::new(),
            left: Vec::new(),
        }
    }

    /// Does what the script asks for. `args` is a JSON array.
    pub fn call(&mut self, name: &str, json: &str) -> Result<Answer, Failure> {
        let mut args = Args {
            function: format!("ash.{name}"),
            values: VecDeque::new(),
        };
        args.values = serde_json::from_str(json).map_err(|error| args.wrong(&error.to_string()))?;
        match name {
            "run" => self.run(&mut args),
            "ard" => self.tool(Tool::Ard, &mut args),
            "aed" => self.tool(Tool::Aed, &mut args),
            "start" => self.start(&mut args),
            "wait" => self.wait(&mut args),
            "stop" => self.stop(&mut args),
            "status" => self.status(&mut args),
            "log" => self.log(&mut args),
            _ => self.slots(),
        }
    }

    /// Hides the values of this place from now on.
    fn learn(&mut self, place: &Place) {
        self.secrets = std::mem::take(&mut self.secrets).and(&Secrets::of(place));
    }

    fn place(
        &mut self,
        args: &Args,
        slot: Option<String>,
        cwd: Option<String>,
        env: Option<BTreeMap<String, Value>>,
        env_file: Option<Paths>,
    ) -> Result<Place, Failure> {
        let mut place = match (slot, cwd) {
            (Some(_), Some(_)) => return Err(args.wrong("give either slot or cwd")),
            (Some(slot), None) => self.session.state()?.slot(&slot)?,
            (None, Some(cwd)) => place_of(Path::new(&cwd), &self.session.state()?, &self.current)?,
            (None, None) => self.place.clone(),
        };
        for (name, value) in env.unwrap_or_default() {
            let problem = || args.wrong(&format!("env.{name} has to be a string"));
            let value = plain(&value).ok_or_else(problem)?;
            place.own_env.vars.insert(name, value);
        }
        let files = env_file.map_or(Vec::new(), |files| match files {
            Paths::One(file) => vec![file],
            Paths::Several(files) => files,
        });
        place.own_env.files = env_file::paths(files, &self.current);
        self.learn(&place);
        Ok(place)
    }

    fn new_op(&mut self) -> Op {
        self.last_op += 1;
        self.last_op
    }

    /// Does something slow without the script.
    fn later(&mut self, work: impl FnOnce() -> Result<String, Failure> + Send + 'static) -> Answer {
        let op = self.new_op();
        let messages = self.messages.clone();
        thread::spawn(move || messages.send(Message::Done(op, work())));
        Answer::Later(op)
    }

    fn run(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        let script = args.command()?;
        let options: RunOptions = args.options()?;
        args.end()?;
        let timeout = args.millis("timeoutMs", options.timeout_ms)?;
        let detach_after = args.millis("detachAfterMs", options.detach_after_ms)?;
        let place = self.place(
            args,
            options.slot,
            options.cwd,
            options.env,
            options.env_file,
        )?;
        // The others end with the script at the latest.
        let job_timeout = detach_after.and(self.job_timeout);
        let config = Config {
            detach_after,
            timeout: timeout.or(job_timeout).filter(|timeout| !timeout.is_zero()),
            concurrency: 1,
            ..self.config.clone()
        };
        Ok(self.enqueue(place, script, options.input, timeout, config, None))
    }

    /// `ash.ard` and `ash.aed`
    fn tool(&mut self, tool: Tool, args: &mut Args) -> Result<Answer, Failure> {
        let example = match tool {
            Tool::Ard => "['symbol', 'src/a.rs', 'open_file']",
            Tool::Aed => "['apply', 'src/a.rs'], { input: EDITS }",
        };
        let words = tool.command(args.words(example)?);
        let options: ToolOptions = args.options()?;
        args.end()?;
        let timeout = args.millis("timeoutMs", options.timeout_ms)?;
        let place = self.place(args, options.slot, options.cwd, None, None)?;
        let place = names::in_session(place, &self.session);
        let script = Script::from_argv(&words).expect("there is a program");
        let config = Config {
            detach_after: None,
            timeout: timeout.filter(|timeout| !timeout.is_zero()),
            concurrency: 1,
            ..self.config.clone()
        };
        Ok(self.enqueue(place, script, options.input, timeout, config, Some(tool)))
    }

    fn enqueue(
        &mut self,
        place: Place,
        script: Script,
        input: Option<String>,
        timeout: Option<Duration>,
        config: Config,
        tool: Option<Tool>,
    ) -> Answer {
        let op = self.new_op();
        self.queue.push_back(Queued {
            op,
            config,
            run: Run {
                places: vec![place],
                script,
                takes_stdin: input.is_some(),
                capture: Mode::Split,
                options: Overrides {
                    timeout,
                    ..Overrides::default()
                },
                called_at: Instant::now(),
            },
            input,
            tool,
        });
        self.start_next();
        Answer::Later(op)
    }

    /// Starts as many commands as may run at the same time.
    fn start_next(&mut self) {
        while self.running.len() < self.config.concurrency
            && let Some(queued) = self.queue.pop_front()
        {
            let Queued {
                op,
                run,
                config,
                input,
                tool,
            } = queued;
            // Only now, since a command before this one can give a name to
            // another directory.
            if tool == Some(Tool::Aed)
                && let Err(failure) = self
                    .scope
                    .check(&run.script.steps[0].commands[0].argv, &run.places[0])
            {
                let _ = self.messages.send(Message::Done(op, Err(failure)));
                continue;
            }
            let input = input.map(|text| self.session.input(&text)).transpose();
            let started = input.and_then(|input| {
                let takes = Takes {
                    input,
                    ..Takes::default()
                };
                jobs::start(run, &self.session, &config, takes)
            });
            let started = match started {
                Ok(started) => started,
                Err(error) => {
                    let _ = self.messages.send(Message::Done(op, Err(error.into())));
                    continue;
                }
            };
            let job = &started.jobs[0];
            let command = Command::of(Some(job.run), None, &job.place, &job.script);
            let running = Running {
                remote: started.connection.remote(),
                command,
            };
            self.running.insert(op, running);
            let (session, messages) = (self.session.clone(), self.messages.clone());
            let (place, scope) = (job.place.clone(), Arc::clone(&self.scope));
            let leave_at = config.detach_after.map(|time| Instant::now() + time);
            thread::spawn(move || {
                let call = started.finish(&session, leave_at);
                let value = call.map_err(Failure::from).and_then(|call| match tool {
                    Some(tool) => tool.answer(&call.targets[0], &place, &scope),
                    None => Ok(json(&run_value(&call.targets[0], &place, Mode::Split))),
                });
                messages.send(Message::Done(op, value))
            });
        }
    }

    /// Takes note of the end of an operation. Has to be called for each.
    pub fn done(&mut self, op: Op, result: &Result<String, Failure>) {
        let value = result.as_ref().ok();
        let value: Option<Value> = value.and_then(|value| serde_json::from_str(value).ok());
        let value = value.unwrap_or_default();
        let results = value
            .as_array()
            .map_or(std::slice::from_ref(&value), Vec::as_slice);
        let logs = results
            .iter()
            .filter_map(|result| result["logPath"].as_str());
        let sizes = logs.filter_map(|log| Path::new(log).metadata().ok());
        self.printed += sizes.map(|log| log.len()).sum::<u64>();
        if let Some(Running { mut command, .. }) = self.running.remove(&op)
            && let Some(Value::String(job)) = value.get("jobId")
        {
            command.job = Some(job.clone());
            self.left.push(command);
        }
        self.start_next();
    }

    fn start(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        let name = match args.next() {
            Value::String(name) if crate::session::is_name(&name) => name,
            _ => {
                let problem = "a job needs a name first, of lowercase letters, digits, '-' and \
                               '_', as in ash.start('api-srv', ['npm', 'run', 'dev'])";
                return Err(args.wrong(problem));
            }
        };
        let script = args.command()?;
        let options: StartOptions = args.options()?;
        args.end()?;
        let limit = args.millis("waitTimeoutMs", options.wait_timeout_ms)?;
        let ready = Ready {
            port: options.wait_port,
            pattern: options.wait_pattern,
            http: options.wait_http,
            timeout_ms: limit.unwrap_or(DEFAULT_READY_WAIT).as_millis() as u64,
        };
        let input = options
            .input
            .as_deref()
            .map(|text| self.session.input(text));
        let new = NewJob {
            place: self.place(
                args,
                options.slot,
                options.cwd,
                options.env,
                options.env_file,
            )?,
            name,
            script,
            ready,
            input: input.transpose()?,
        };
        let Launched {
            connection,
            job,
            watch,
        } = background::launch(new, &self.session, false)?;
        let command = Command::of(Some(job.run), job.name.as_deref(), &job.place, &job.script);
        if options.keep == Some(true) {
            connection.leave(&job);
            self.left.push(command);
        } else {
            self.services.push(Service {
                connection,
                command,
            });
        }
        let session = self.session.clone();
        Ok(self.later(move || {
            let started = watch.begin(&job)?;
            let title = started.record.title();
            let waited = crate::output::duration(started.waited.as_millis() as u64);
            let answer = started.last_answer.map(|answer| format!(": {answer}"));
            let answer = answer.unwrap_or_default();
            let message = match started.beginning {
                Beginning::Runs => return Ok(json(&job_value(&started.record))),
                Beginning::Ended => {
                    let end = Target::new(&job, started.record.now()).end();
                    format!("{title} has ended before it was ready: {end}")
                }
                Beginning::NotReady => {
                    background::stop(vec![started.record], STOP_GRACE, &session)?;
                    format!("{title} was not ready after {waited} and has been stopped{answer}")
                }
            };
            let last = last_lines(&job.log);
            Err(Failure {
                log: Some(job.log.into()),
                ..Error::new(ErrorCode::NotReady, message + &last).into()
            })
        }))
    }

    fn wait(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        let id = args.job()?;
        let options: WaitOptions = args.options()?;
        args.end()?;
        let limit = args.millis("timeoutMs", options.timeout_ms)?;
        let record = self.session.find(Some(&id))?;
        self.learn(&record.job.place);
        let session = self.session.clone();
        Ok(self.later(move || {
            let mode = record.job.capture;
            let record = background::wait(vec![record], limit, &session)?.remove(0);
            let target = Target::new(&record.job, record.now());
            Ok(json(&run_value(&target, &record.job.place, mode)))
        }))
    }

    fn stop(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        let id = args.job()?;
        args.end()?;
        let record = self.session.find(Some(&id))?;
        self.left
            .retain(|command| command.run != Some(record.job.run));
        let session = self.session.clone();
        Ok(self.later(move || {
            let stopped = background::stop(vec![record], STOP_GRACE, &session)?;
            Ok(json(&job_value(&stopped[0].record)))
        }))
    }

    fn status(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        if args.values.iter().all(Value::is_null) {
            let first = self.session.state()?.first_run;
            let is_job = |record: &Record| {
                record.job.name.is_some() && record.job.run >= first || record.is_open()
            };
            let jobs = self.session.records().filter(is_job);
            let jobs: Vec<_> = jobs.map(|record| job_value(&record)).collect();
            return Ok(Answer::Now(json(&jobs)));
        }
        let id = args.job()?;
        args.end()?;
        match self.session.find(Some(&id)) {
            Ok(record) => Ok(Answer::Now(json(&job_value(&record)))),
            Err(error) if error.code == ErrorCode::NotFound => Ok(Answer::Now("null".to_owned())),
            Err(error) => Err(error.into()),
        }
    }

    fn log(&mut self, args: &mut Args) -> Result<Answer, Failure> {
        let id = args.job()?;
        let tail = match args.next() {
            Value::Null => None,
            Value::Number(tail) if tail.as_u64().is_some() => tail.as_u64(),
            _ => return Err(args.wrong("the second argument is a number of lines")),
        };
        args.end()?;
        let record = self.session.find(Some(&id))?;
        self.learn(&record.job.place);
        let (mut text, _) = plain_end(record.job.log.as_path())?;
        if let Some(tail) = tail {
            let lines = text.split_inclusive('\n').rev().take(tail as usize);
            let length = lines.map(str::len).sum::<usize>();
            text.drain(..text.len() - length);
        }
        Ok(Answer::Now(json(&text)))
    }

    fn slots(&mut self) -> Result<Answer, Failure> {
        let state = self.session.state()?;
        let slots = state.slots.into_iter().map(|(name, slot)| SlotValue {
            name,
            dir: slot.dir.shown().into_owned(),
            env_names: slot.env.names(),
            env_files: slot.env.paths(),
        });
        Ok(Answer::Now(json(&slots.collect::<Vec<_>>())))
    }

    // ----- The end -----

    /// Ends everything that the script has started, unless it is to go on.
    /// Returns what was ended, and what goes on.
    pub fn end(mut self, messages: &Receiver<Message>) -> (Vec<Command>, Vec<Command>) {
        let queue = std::mem::take(&mut self.queue);
        let queued = queue
            .iter()
            .map(|Queued { run, .. }| Command::of(None, None, &run.places[0], &run.script));
        let queued: Vec<_> = queued.collect();
        let services = std::mem::take(&mut self.services);
        let running = self.running.values().map(|running| &running.command);
        let commands = services.iter().map(|service| &service.command);
        let mut ended: Vec<Command> = running.chain(commands).cloned().collect();

        for running in self.running.values() {
            running.remote.cancel(None);
        }
        for service in &services {
            service.connection.remote().cancel(None);
        }
        for service in services {
            service.connection.finish(None);
        }
        let until = Instant::now() + LAST_WAIT;
        while !self.running.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            match messages.recv_timeout(left) {
                Ok(Message::Done(op, result)) => self.done(op, &result),
                Ok(Message::Signal) => {}
                Err(_) => break,
            }
        }
        let status = |command: &Command| {
            let record = command.run.and_then(|run| self.session.load(run));
            record.map(|record| record.outcome.status)
        };
        // Some may have ended by themselves just before.
        ended.retain(|command| status(command) == Some(Status::Interrupted));
        ended.sort_by_key(|command| command.run);
        ended.extend(queued);
        let is_open = |command: &Command| status(command).is_some_and(Status::is_open);
        (
            ended,
            self.left
                .iter()
                .filter(|command| is_open(command))
                .cloned()
                .collect(),
        )
    }
}

// ----- Values -----

fn run_value(target: &Target, place: &Place, mode: Mode) -> RunValue {
    let is_open = target.is_open();
    let read = |path: &Path| plain_end(path).unwrap_or_default();
    let ((stdout, out_cut), (stderr, err_cut)) = match mode {
        Mode::Split => (
            read(&stream_log(&target.log, "out")),
            read(&stream_log(&target.log, "err")),
        ),
        Mode::Merged => (read(&target.log), Default::default()),
    };
    let mut notes = target.notes();
    // To look through a long log takes time, and here nothing has failed.
    let size = target.log.metadata().map_or(0, |log| log.len());
    let Errors {
        first: errors,
        more: more_errors,
        mut failed_tests,
    } = if target.outcome.is_ok() && size > MAX_LOOKED_THROUGH {
        notes.push("the log is long, so nobody has looked for errors in it".to_owned());
        Default::default()
    } else {
        errors::find(&target.log, place.dir.as_path()).unwrap_or_default()
    };
    let reasons = results::load(&target.log);
    let unnamed = reasons.iter().filter(|reason| reason.line == 0);
    failed_tests.extend(unnamed.map(|reason| FailedTest {
        name: reason.test.clone(),
        file: None,
        line: None,
        log_line: None,
    }));
    let reasons = reasons.into_iter().take(MAX_REASONS);
    let reasons = reasons.map(|reason| ReasonValue {
        text: reason.lines().join("\n"),
        test: reason.test,
        log_line: Some(reason.line).filter(|line| *line > 0),
    });
    RunValue {
        errors,
        reasons: reasons.collect(),
        more_errors,
        failed_tests,
        code: target.outcome.exit_code.filter(|_| !is_open),
        stdout,
        stderr,
        status: target.outcome.status,
        signal: target.outcome.signal.clone(),
        duration_ms: target.outcome.duration_ms,
        truncated: out_cut || err_cut,
        slot: target.slot.clone(),
        dir: target.dir.clone(),
        run: target.run,
        job_id: target.job.clone(),
        log_path: target.log.to_string_lossy().into_owned(),
        notes,
    }
}

fn job_value(record: &Record) -> JobValue {
    let target = Target::new(&record.job, record.now());
    let is_open = target.is_open();
    JobValue {
        name: target.job,
        run: target.run,
        pid: record.pid(),
        status: target.outcome.status,
        code: target.outcome.exit_code.filter(|_| !is_open),
        slot: target.slot,
        dir: target.dir,
        command: record.job.script.source(),
        duration_ms: target.outcome.duration_ms,
        log_path: target.log.to_string_lossy().into_owned(),
    }
}

/// The last part of a log without colours, and whether that is not all of it.
fn plain_end(path: &Path) -> Result<(String, bool), Error> {
    fold::plain_end(path, MAX_STREAM)
        .map_err(|error| Error::io(format!("cannot read the log {}: {error}", path.display())))
}

/// What a job has said last, to see why it has failed.
fn last_lines(log: &Text) -> String {
    let (text, _) = plain_end(log.as_path()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().rev().take(5).collect();
    let lines = lines
        .iter()
        .rev()
        .map(|line| format!("\n  {}", fold::cut(line, 300)));
    lines.collect()
}
