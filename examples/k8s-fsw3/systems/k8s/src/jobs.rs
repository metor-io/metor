//! `jobs`: progress of Jobs, and when CronJobs last ran.

use k8s_openapi::api::batch::v1::{CronJob, Job};
use metor_fsw_3::{Fields, Frame, FrameMap, FrameStr, MakeError, Output, Stop, Timestamp, system};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::{Client, Feed};
use crate::sample::{KindParams, Pace, count, len, since, text};
use crate::table::{Entry, GONE, GONE_CODE, Row, Table, insert, union};

/// One job.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct JobStats {
    pub status: FrameStr<32>,
    #[fsw(metadata(enum_variants = "Unknown,Running,Failed,Complete,Suspended,,,,Gone"))]
    pub status_code: u32,
    pub active: u32,
    pub succeeded: u32,
    pub failed: u32,
    #[fsw(unit = "s")]
    pub age_s: f64,
    /// From start to finish, or to now while the job runs.
    #[fsw(unit = "s")]
    pub duration_s: f64,
}

impl Entry for JobStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            status_code: GONE_CODE,
            active: 0,
            ..self
        }
    }
}

/// One cron job.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[repr(C)]
pub struct CronJobStats {
    pub status: FrameStr<16>,
    pub schedule: FrameStr<48>,
    pub suspended: u32,
    /// Jobs running now.
    pub active: u32,
    /// Since it last started a job, or NaN if it never has.
    #[fsw(unit = "s")]
    pub since_last_s: f64,
}

impl Entry for CronJobStats {
    fn gone(self) -> Self {
        Self {
            status: text(GONE),
            active: 0,
            ..self
        }
    }
}

/// The jobs of one namespace.
#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Debug)]
#[repr(C)]
pub struct NsJobs {
    pub jobs: FrameMap<String, JobStats>,
    pub cronjobs: FrameMap<String, CronJobStats>,
}

/// Every job, by namespace, kind, and name.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes)]
#[frame(name = "jobs", max_len = 192 * 1024)]
#[repr(C)]
pub struct Jobs {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// 1 while the API server answers.
    pub connected: u32,
    pub total: u32,
    /// Objects written after the cut to `max_items` of each kind.
    pub shown: u32,
    pub running: u32,
    pub failed: u32,
    pub cronjobs: u32,
    pub namespaces: FrameMap<String, NsJobs>,
}

/// The meaning of `status_code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Code {
    Running = 1,
    Failed = 2,
    Complete = 3,
    Suspended = 4,
}

fn state(job: &Job) -> (&'static str, Code) {
    let conditions = job.status.as_ref().and_then(|s| s.conditions.as_ref());
    let is = |kind: &str| {
        conditions
            .into_iter()
            .flatten()
            .any(|c| c.type_ == kind && c.status == "True")
    };
    if is("Failed") {
        ("Failed", Code::Failed)
    } else if is("Complete") {
        ("Complete", Code::Complete)
    } else if is("Suspended") {
        ("Suspended", Code::Suspended)
    } else {
        ("Running", Code::Running)
    }
}

fn job_stats(job: &Job, now: Timestamp) -> JobStats {
    let status = job.status.clone().unwrap_or_default();
    let (name, code) = state(job);
    let running = since(status.start_time.as_ref(), now);
    let idle = match code {
        Code::Running => 0.0,
        _ => since(ended(job), now),
    };
    JobStats {
        status: text(name),
        status_code: code as u32,
        active: count(status.active),
        succeeded: count(status.succeeded),
        failed: count(status.failed),
        age_s: since(job.metadata.creation_timestamp.as_ref(), now),
        duration_s: running - idle,
    }
}

/// When the job stopped running. Only a completed job has a completion time.
fn ended(job: &Job) -> Option<&k8s_openapi::apimachinery::pkg::apis::meta::v1::Time> {
    let status = job.status.as_ref()?;
    let conditions = status.conditions.iter().flatten();
    let last = conditions
        .filter(|c| c.status == "True")
        .filter_map(|c| c.last_transition_time.as_ref())
        .max_by_key(|time| time.0);
    status.completion_time.as_ref().or(last)
}

fn cronjob_stats(cronjob: &CronJob, now: Timestamp) -> CronJobStats {
    let spec = cronjob.spec.as_ref();
    let status = cronjob.status.as_ref();
    let suspended = spec.and_then(|s| s.suspend).unwrap_or(false);
    let active = status.and_then(|s| s.active.as_ref()).map_or(0, Vec::len);
    CronJobStats {
        status: text(match (suspended, active) {
            (true, _) => "Suspended",
            (false, 0) => "Waiting",
            (false, _) => "Running",
        }),
        schedule: text(spec.map_or("", |s| &s.schedule)),
        suspended: suspended.into(),
        active: len(active),
        since_last_s: since(status.and_then(|s| s.last_schedule_time.as_ref()), now),
    }
}

/// The jobs system's state.
#[derive(Debug)]
pub struct JobsState {
    pace: Pace,
    client: Client,
    feeds: (Feed<Job>, Feed<CronJob>),
    jobs: Table<JobStats>,
    cronjobs: Table<CronJobStats>,
}

impl JobsState {
    pub fn new(p: KindParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        Ok(Self {
            pace: Pace::new(p.rate_hz),
            feeds: (client.watch(), client.watch()),
            jobs: Table::new("jobs", p.max_items),
            cronjobs: Table::new("cronjobs", p.max_items),
            client,
        })
    }

    /// Reads the jobs, and returns the frame's fixed part once there is one.
    fn sample(&mut self, now: Timestamp) -> Option<Jobs> {
        self.client.log_reports();
        let jobs = self.feeds.0.objects()?;
        let cronjobs = self.feeds.1.objects()?;
        let jobs: Vec<_> = jobs
            .iter()
            .map(|o| Row::new(&**o, job_stats(o, now)))
            .collect();
        let cronjobs: Vec<_> = cronjobs
            .iter()
            .map(|o| Row::new(&**o, cronjob_stats(o, now)))
            .collect();
        let with = |code| {
            let code = code as u32;
            len(jobs.iter().filter(|r| r.value.status_code == code).count())
        };
        let fixed = Jobs {
            timestamp: now,
            connected: self.client.connected().into(),
            total: len(jobs.len() + cronjobs.len()),
            shown: 0,
            running: with(Code::Running),
            failed: with(Code::Failed),
            cronjobs: len(cronjobs.len()),
            namespaces: FrameMap::EMPTY,
        };
        self.jobs.update(jobs);
        self.cronjobs.update(cronjobs);
        Some(Jobs {
            shown: len(self.jobs.shown() + self.cronjobs.shown()),
            ..fixed
        })
    }

    fn write(&self, fixed: &Jobs, out: &mut Output<Jobs>) {
        let mut namespaces = union([self.jobs.namespaces()]);
        namespaces.extend(self.cronjobs.namespaces());
        let empty = NsJobs {
            jobs: FrameMap::EMPTY,
            cronjobs: FrameMap::EMPTY,
        };
        // A failed write is counted and logged by the runtime.
        let _ = out.write_with(fixed, |w| {
            w.map(
                |f| &f.namespaces,
                namespaces.len(),
                |m| {
                    for namespace in namespaces {
                        let jobs = self.jobs.within(namespace);
                        let cronjobs = self.cronjobs.within(namespace);
                        let mut entry = m.insert(namespace, &empty)?;
                        entry.map(|n| &n.jobs, jobs.len(), |m| insert(m, jobs))?;
                        entry.map(|n| &n.cronjobs, cronjobs.len(), |m| insert(m, cronjobs))?;
                    }
                    Ok(())
                },
            )
        });
    }
}

#[system]
/// Writes every job `rate_hz` times a second.
pub async fn jobs(#[state] state: &mut JobsState, jobs: &mut Output<Jobs>, stop: Stop) {
    while state.pace.wait(&stop).await {
        if let Some(fixed) = state.sample(Timestamp::now()) {
            state.write(&fixed, jobs);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn job(status: Value) -> Job {
        serde_json::from_value(json!({"metadata": {}, "status": status})).expect("a job")
    }

    /// 100 s after the jobs below start.
    fn now() -> Timestamp {
        let time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time =
            serde_json::from_str("\"2026-01-01T00:01:40Z\"").expect("a time");
        Timestamp(time.0.as_microsecond())
    }

    #[test]
    fn test_running_job() {
        let stats = job_stats(
            &job(json!({"active": 1, "startTime": "2026-01-01T00:00:00Z"})),
            now(),
        );
        assert_eq!(stats.status_code, Code::Running as u32);
        assert_eq!((stats.active, stats.duration_s), (1, 100.0));
    }

    #[test]
    fn test_ended_jobs_keep_their_duration() {
        let ended = |kind: &str| {
            job(json!({"startTime": "2026-01-01T00:00:00Z", "conditions": [
                {"type": kind, "status": "True", "lastTransitionTime": "2026-01-01T00:00:30Z"}]}))
        };
        let failed = job_stats(&ended("Failed"), now());
        assert_eq!((failed.status_code, failed.duration_s), (2, 30.0));
        assert_eq!(job_stats(&ended("Complete"), now()).status_code, 3);
        assert!(job_stats(&job(json!({})), now()).duration_s.is_nan());
    }

    #[test]
    fn test_cronjob() {
        let cronjob = |suspend: bool| -> CronJob {
            serde_json::from_value(json!({"metadata": {}, "spec": {
                "schedule": "*/5 * * * *", "suspend": suspend, "jobTemplate": {}}}))
            .expect("a cron job")
        };
        let stats = cronjob_stats(&cronjob(false), now());
        assert_eq!(stats.schedule.to_str(), Ok("*/5 * * * *"));
        assert_eq!(stats.status.to_str(), Ok("Waiting"));
        assert!(stats.since_last_s.is_nan());
        assert_eq!(cronjob_stats(&cronjob(true), now()).suspended, 1);
    }
}
