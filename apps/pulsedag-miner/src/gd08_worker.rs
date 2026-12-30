//! CPU worker for GD-08 mining work served by a node on the same machine (#1466).
//!
//! The worker trusts its own node for the block, and holds only the chain identity. It
//! receives a header and returns a job ID and a nonce. The explicit GD-08 study
//! command uses this worker only for the reserved K=32 settlement study.

use std::{net::SocketAddr, ops::ControlFlow, sync::Arc, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use pulsedag_core::{header_v3::BlockHeaderV3, pow_v3::pulsehash_cpu_study::CpuProfile};
use reqwest::{redirect::Policy, Client, Response, StatusCode};
use serde::Deserialize;

use crate::protocol_backend::ProtocolNoncePartition;

/// Nonces tried before asking whether there is newer work.
const SLICE: u64 = 1 << 16;
const TIMEOUT: Duration = Duration::from_secs(15);
const FIRST_RETRY: Duration = Duration::from_millis(50);
const LAST_RETRY: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Work {
    chain_id: String,
    job_id: String,
    header: BlockHeaderV3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gd08WorkerEvent {
    /// The node acknowledged this block after writing it.
    Mined(String),
    /// The node no longer holds the job, so this block was not used.
    Stale(String),
    /// The reply to this block was lost and the node no longer holds its job. It may
    /// or may not have been written.
    Unconfirmed(String),
    /// The node did not answer or is not ready. The worker waits and tries again.
    Retrying(String),
}

pub struct Gd08Worker {
    client: Client,
    url: String,
    profile: Arc<CpuProfile>,
    partition: ProtocolNoncePartition,
}

impl Gd08Worker {
    /// `path` is where the node serves its work, starting with a slash. Workers that
    /// share a node should use different lanes of one stride.
    pub fn new(
        node: SocketAddr,
        path: &str,
        profile: CpuProfile,
        lane: u64,
        stride: u64,
    ) -> Result<Self> {
        ensure!(node.ip().is_loopback(), "the node must be on this machine");
        ensure!(path.starts_with('/'), "the path must start with a slash");
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(TIMEOUT)
                .build()?,
            url: format!("http://{node}{path}"),
            profile: Arc::new(profile),
            partition: ProtocolNoncePartition::new(lane, stride, u64::MAX)?,
        })
    }

    /// Mine until `observe` breaks. An error means that node and worker disagree on the
    /// protocol, so trying again would not help.
    pub async fn run(
        &self,
        mut observe: impl FnMut(Gd08WorkerEvent) -> ControlFlow<()>,
    ) -> Result<()> {
        let mut retry = FIRST_RETRY;
        let (mut current, mut tried) = (String::new(), 0);
        loop {
            let work = match self.fetch().await? {
                Ok(work) => work,
                Err(reason) => {
                    if observe(Gd08WorkerEvent::Retrying(reason)).is_break() {
                        return Ok(());
                    }
                    pause(&mut retry).await;
                    continue;
                }
            };
            retry = FIRST_RETRY;
            if work.job_id != current {
                (current, tried) = (work.job_id.clone(), 0);
            }
            let Some((nonce, hash)) = self.search(work.header, tried).await? else {
                tried += SLICE;
                continue;
            };
            // Never offer this nonce again, whatever the node answers.
            tried += SLICE;
            if self
                .submit(&work.job_id, nonce, hash, &mut observe)
                .await?
                .is_break()
            {
                return Ok(());
            }
        }
    }

    /// The inner error is worth a retry.
    async fn fetch(&self) -> Result<Result<Work, String>> {
        let response = match self.client.get(&self.url).send().await {
            Ok(response) => response,
            Err(error) => return Ok(Err(error.to_string())),
        };
        if response.status().is_server_error() {
            return Ok(Err(refusal(response).await));
        }
        ensure!(
            response.status() == StatusCode::OK,
            "work request refused: {}",
            refusal(response).await
        );
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let work: Work = serde_json::from_slice(&body).context("unreadable work")?;
        ensure!(
            work.chain_id == self.profile.chain_id(),
            "the node serves another chain"
        );
        Ok(Ok(work))
    }

    /// One slice of this worker's lane, starting after `tried` of its nonces.
    async fn search(&self, mut header: BlockHeaderV3, tried: u64) -> Result<Option<(u64, String)>> {
        let (profile, partition) = (self.profile.clone(), self.partition);
        tokio::task::spawn_blocking(move || {
            let bits = header.difficulty;
            let job = profile.prepare(&header, bits)?;
            for iteration in tried..tried + SLICE {
                let Some(nonce) = partition.nonce_at(iteration)? else {
                    bail!("nonce space exhausted");
                };
                if job.meets_target(nonce) {
                    header.nonce = nonce;
                    let hash = profile.verify_header(&header, bits)?.block_hash;
                    return Ok(Some((nonce, hash)));
                }
            }
            Ok(None)
        })
        .await?
    }

    /// Repeat until the node answers: a repeated solution returns the first receipt.
    async fn submit(
        &self,
        job_id: &str,
        nonce: u64,
        hash: String,
        observe: &mut impl FnMut(Gd08WorkerEvent) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        let body = serde_json::json!({ "job_id": job_id, "nonce": nonce });
        let (mut retry, mut reply_lost) = (FIRST_RETRY, false);
        loop {
            let reason = match self.client.post(&self.url).json(&body).send().await {
                Ok(response) if response.status() == StatusCode::CREATED => {
                    match response.text().await {
                        Ok(receipt) => {
                            ensure!(receipt == hash, "the node acknowledged another block");
                            return Ok(observe(Gd08WorkerEvent::Mined(hash)));
                        }
                        Err(error) => {
                            reply_lost = true;
                            error.to_string()
                        }
                    }
                }
                Ok(response) if response.status() == StatusCode::CONFLICT => {
                    return Ok(observe(if reply_lost {
                        Gd08WorkerEvent::Unconfirmed(hash)
                    } else {
                        Gd08WorkerEvent::Stale(hash)
                    }));
                }
                // The node may fail after writing, so the outcome is open.
                Ok(response) if response.status().is_server_error() => {
                    reply_lost = true;
                    refusal(response).await
                }
                Ok(response) => bail!("solution refused: {}", refusal(response).await),
                Err(error) => {
                    reply_lost |= !error.is_connect();
                    error.to_string()
                }
            };
            if observe(Gd08WorkerEvent::Retrying(reason)).is_break() {
                return Ok(ControlFlow::Break(()));
            }
            pause(&mut retry).await;
        }
    }
}

async fn pause(retry: &mut Duration) {
    tokio::time::sleep(*retry).await;
    *retry = (*retry * 2).min(LAST_RETRY);
}

async fn refusal(response: Response) -> String {
    let status = response.status();
    let reason = response.text().await.unwrap_or_default();
    format!("{status} {}", reason.chars().take(200).collect::<String>())
}
