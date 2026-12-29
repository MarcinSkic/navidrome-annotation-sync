//! Glue between Navidrome and the sync: the schedule, the task queue and the HTTP host service.

use extism_pdk::{info, warn};
use nd_pdk::{
    host::{self, http::HTTPRequest, scheduler, task},
    lifecycle::{self, InitProvider},
    scheduler::{CallbackProvider, Error as SchedulerError, SchedulerCallbackRequest},
    taskworker::{Error as TaskError, TaskExecuteProvider, TaskExecuteRequest},
};

use crate::{
    config::Config,
    navidrome::{Http, Request, Response},
    run::{Level, sync_pair},
};

const QUEUE: &str = "sync";
const RECURRING: &str = "recurring";
const AT_START: &str = "at-start";
/// Navidrome may still be starting when the plugin is loaded.
const START_DELAY_SECONDS: i32 = 15;
/// Navidrome allows 5 logins in 20 seconds from one address.
const DELAY_BETWEEN_PAIRS_MS: i64 = 10_000;

#[derive(Default)]
struct Plugin;

nd_pdk::register_lifecycle_init!(Plugin);
nd_pdk::register_scheduler_callback!(Plugin);
nd_pdk::register_taskworker_task_execute!(Plugin);

fn load_config() -> Result<Config, String> {
    Config::load(|key| host::config::get(key).ok().flatten())
}

impl InitProvider for Plugin {
    fn on_init(&self) -> Result<(), lifecycle::Error> {
        let config = load_config().map_err(lifecycle::Error::new)?;
        let failed = |what: &str, error| lifecycle::Error::new(format!("{what}: {error}"));
        task::create_queue(
            QUEUE,
            task::QueueConfig {
                concurrency: 1,
                // The next scheduled run is the retry.
                max_retries: 0,
                backoff_ms: 0,
                delay_ms: DELAY_BETWEEN_PAIRS_MS,
                retention_ms: 0,
            },
        )
        .map_err(|error| failed("cannot create the task queue", error))?;
        // Tasks left from before a restart may point at account pairs that have changed since.
        task::clear_queue(QUEUE).map_err(|error| failed("cannot clear the task queue", error))?;
        scheduler::schedule_recurring(&config.schedule, "", RECURRING)
            .map_err(|error| failed("cannot schedule the sync", error))?;
        scheduler::schedule_one_time(START_DELAY_SECONDS, "", AT_START)
            .map_err(|error| failed("cannot schedule the first sync", error))?;
        info!(
            "{} account pairs, schedule {:?}, {}",
            config.pairs.len(),
            config.schedule,
            if config.dry_run {
                "dry run"
            } else {
                "changes will be written"
            },
        );
        Ok(())
    }
}

impl CallbackProvider for Plugin {
    fn on_callback(&self, _: SchedulerCallbackRequest) -> Result<(), SchedulerError> {
        let config = load_config().map_err(SchedulerError::new)?;
        // Runs that have not started yet would only repeat this one.
        task::clear_queue(QUEUE).map_err(|error| SchedulerError::new(error.to_string()))?;
        for index in 0..config.pairs.len() {
            // The payload is stored on disk, so it names the pair by position and holds no password.
            task::enqueue(QUEUE, index.to_string().into_bytes())
                .map_err(|error| SchedulerError::new(error.to_string()))?;
        }
        Ok(())
    }
}

impl TaskExecuteProvider for Plugin {
    fn on_task_execute(&self, request: TaskExecuteRequest) -> Result<String, TaskError> {
        let config = load_config().map_err(TaskError::new)?;
        let pair = std::str::from_utf8(&request.payload)
            .ok()
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| config.pairs.get(index))
            .ok_or_else(|| TaskError::new("unknown account pair"))?;
        let label = pair.label();
        let log = |level, line: String| match level {
            Level::Info => info!("[{label}] {line}"),
            Level::Warn => warn!("[{label}] {line}"),
        };
        let summary =
            sync_pair(&HostHttp, &log, &config, pair).map_err(|error| TaskError::new(format!("[{label}] {error}")))?;
        log(Level::Info, summary.clone());
        Ok(summary)
    }
}

struct HostHttp;

impl Http for HostHttp {
    fn send(&self, request: Request) -> Result<Response, String> {
        let response = host::http::send(HTTPRequest {
            method: request.method.into(),
            url: request.url,
            headers: request
                .headers
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
            no_follow_redirects: true,
            body: request.body.into_bytes(),
            timeout_ms: request.timeout_ms,
        })
        .map_err(|error| error.to_string())?
        .ok_or("no response")?;
        Ok(Response {
            status: response.status_code,
            headers: response.headers.into_iter().collect(),
            body: response.body,
        })
    }
}
