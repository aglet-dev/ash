//! `ash again`

use std::time::Instant;

use ash::background::NewJob;
use ash::capture::Mode;
use ash::config::Config;
use ash::config::variable;
use ash::jobs;
use ash::model::Error;
use ash::output::Target;
use ash::protocol::Job;
use ash::rerun;

use super::background::begin;
use super::run::execute;
use super::{Context, Response};
use crate::cli::{AgainArgs, HowArgs};

pub fn again(context: &Context, args: AgainArgs, called_at: Instant) -> Result<Response, Error> {
    let given = args.how.limits(&context.limits)?;
    let session = context.session()?;
    let state = session.state()?;
    let chosen = rerun::chosen(
        &args.which.unwrap_or(rerun::Which::Latest),
        &session,
        &state,
    )?;
    let records = chosen.records.into_iter();
    let jobs: Vec<Job> = records.map(|record| record.job).collect();
    let places = jobs.iter().map(|job| rerun::place(job, &state));
    let mut places = places.collect::<Result<Vec<_>, _>>()?;
    let mark = |target: &mut Target, job: &Job| {
        target.command = Some(job.script.source());
        target.repeats = Some(job.run);
        target.without.clone_from(&chosen.without);
        target.outcome.notes.extend(chosen.note.clone());
    };
    // Those of one call have all of this in common.
    let first = &jobs[0];

    if let (Some(name), Some(ready)) = (&first.name, &first.ready) {
        if first.takes_stdin {
            let message = format!("{name} has read an input, which is not kept");
            return Err(Error::usage(message));
        }
        if args.how != HowArgs::default() {
            let message = format!(
                "{name} is a job of 'ash start', which takes only --json, --max-chars and --session"
            );
            return Err(Error::usage(message));
        }
        let config = Config::resolve(&context.limits, variable)?;
        let job = NewJob {
            name: name.clone(),
            place: places.remove(0),
            script: first.script.clone(),
            ready: ready.clone(),
            input: None,
        };
        return begin(context, "again", &session, job, &config, |target| {
            mark(target, first)
        });
    }

    if first.takes_stdin && !args.how.stdin {
        let message = format!(
            "#{} has read an input, which is not kept; give it again with --stdin",
            first.run
        );
        return Err(Error::usage(message));
    }
    let request = jobs::Run {
        places,
        script: first.script.clone(),
        takes_stdin: args.how.stdin,
        capture: Mode::Merged,
        options: given.or(first.options.clone()),
        called_at,
    };
    execute(
        context,
        "again",
        (&session, &state),
        request,
        &args.how,
        |targets| {
            for (target, job) in targets.iter_mut().zip(&jobs) {
                mark(target, job);
            }
        },
    )
}
