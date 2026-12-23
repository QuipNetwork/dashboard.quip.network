// SPDX-License-Identifier: AGPL-3.0-or-later
//! Switching validators while the indexer runs, against fake nodes behind real sockets.
use super::*;
use crate::chain::SyncStateInfo;
use dashboard_store::StoreConfig;
use frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};
use jsonrpsee::{
    RpcModule,
    core::SubscriptionError,
    server::{ServerBuilder, ServerHandle},
    types::ErrorObjectOwned,
};
use parity_scale_codec::{Decode, Encode};
use serde_json::{Value, json};
use std::net::SocketAddr;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const PATIENCE: Duration = Duration::from_secs(30);

fn hash(height: u64) -> BlockHash {
    fork_hash(height, 0)
}
fn fork_hash(height: u64, fork: u8) -> BlockHash {
    let mut bytes = [fork; 32];
    let (prefix, _) = bytes.split_at_mut(8);
    prefix.copy_from_slice(&height.to_le_bytes());
    BlockHash(bytes)
}
fn hex(bytes: impl AsRef<[u8]>) -> Value {
    json!(format!("0x{}", hex::encode(bytes)))
}
fn key(pallet: &str, entry: &str) -> String {
    let address = subxt_core::dynamic::storage(pallet, entry, Vec::<scale_value::Value>::new());
    format!(
        "0x{}",
        hex::encode(subxt_core::storage::get_address_root_bytes(&address))
    )
}
fn refused(message: &str) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32000, message, None::<()>)
}
/// The shared fixture lacks `System.LastRuntimeUpgrade`, which every live node has.
fn metadata() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let fixture = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/chain/runtime-descriptors-v16.scale"
    ));
    let mut decoded = RuntimeMetadataPrefixed::decode(&mut fixture.as_slice())?;
    let RuntimeMetadata::V16(runtime) = &mut decoded.1 else {
        return Err("fixture is not metadata V16".into());
    };
    let mut entries = runtime
        .pallets
        .iter_mut()
        .filter_map(|pallet| pallet.storage.as_mut());
    let mut upgrade = None;
    let mut system = None;
    for storage in entries.by_ref() {
        if let Some(entry) = storage.entries.iter().find(|e| e.name == "DefaultTopology") {
            upgrade = Some(entry.clone());
        }
        if storage.prefix == "System" {
            system = Some(storage);
        }
    }
    let mut upgrade = upgrade.ok_or("fixture has no optional storage entry")?;
    upgrade.name = "LastRuntimeUpgrade".into();
    system
        .ok_or("fixture has no System storage")?
        .entries
        .push(upgrade);
    Ok(decoded.encode())
}

/// One validator. Blocks above its finalized height are on a fork that never finalizes.
struct Chain {
    /// Zero is the indexed chain. Any other value gives different hashes from `forked_from`.
    fork: u8,
    forked_from: u64,
    finalized: watch::Sender<u64>,
    /// Distance from the finalized to the best block. At zero, no best block is announced.
    ahead: u64,
    metadata: Vec<u8>,
}
impl Chain {
    fn finalized(&self) -> u64 {
        *self.finalized.borrow()
    }
    fn block(&self, height: u64) -> Option<BlockHash> {
        let finalized = self.finalized();
        if height > finalized + self.ahead {
            None
        } else if height > finalized {
            Some(fork_hash(height, 0xff))
        } else if self.fork != 0 && height >= self.forked_from {
            Some(fork_hash(height, self.fork))
        } else {
            Some(hash(height))
        }
    }
    fn header(&self, height: u64) -> Value {
        json!({
            "number": format!("0x{height:x}"),
            "parentHash": self.block(height.saturating_sub(1)),
            "stateRoot": hash(0),
            "extrinsicsRoot": hash(0),
            "digest": {"logs": []},
        })
    }
    /// The height of a block this node has, from a hash or a call's last parameter.
    fn height(&self, params: &[Value]) -> Option<u64> {
        let text = params.last()?.as_str()?;
        let bytes = hex::decode(text.trim_start_matches("0x")).ok()?;
        let height = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
        (self.block(height)?.to_string() == text).then_some(height)
    }
    fn answer(&self, method: &str, params: &[Value]) -> Result<Value, ErrorObjectOwned> {
        let first = params.first().and_then(Value::as_str).unwrap_or_default();
        match method {
            "chain_getBlockHash" => {
                let height = u64::from_str_radix(first.trim_start_matches("0x"), 16)
                    .map_err(|error| refused(&error.to_string()))?;
                return Ok(json!(self.block(height)));
            }
            "chain_getFinalizedHead" => return Ok(json!(self.block(self.finalized()))),
            "chain_getHeader" => {
                return Ok(self
                    .height(params)
                    .map_or(Value::Null, |height| self.header(height)));
            }
            "system_health" => return Ok(json!({"isSyncing": false, "peers": 3})),
            "system_syncState" => {
                let height = self.finalized();
                return Ok(json!({"currentBlock": height, "highestBlock": height}));
            }
            _ => {}
        }
        if self.height(params).is_none() {
            return Err(refused("Client error: UnknownBlock: Header was not found"));
        }
        Ok(match (method, first) {
            ("state_getStorageHash", _) => json!(hash(7)),
            ("state_getRuntimeVersion", _) => {
                json!({"specName": "quip", "implName": "fixture", "specVersion": 118, "transactionVersion": 7})
            }
            ("state_getMetadata", _) => hex(&self.metadata),
            ("state_getKeysPaged", _) => json!([]),
            ("state_getStorage", entry) if entry == key("System", "Events") => hex([0]),
            ("state_getStorage", entry) if entry == key("Timestamp", "Now") => {
                hex(1_710_000_000_000_u64.encode())
            }
            ("state_getStorage", entry) if entry == key("Session", "Validators") => {
                hex(vec![[7_u8; 32]].encode())
            }
            ("state_getStorage", entry) if entry == key("Babe", "CurrentSlot") => {
                hex(1_000_005_u64.encode())
            }
            ("state_getStorage", _) => Value::Null,
            ("state_call", "BabeApi_current_epoch") => {
                hex((77_u64, 1_000_000_u64, 2400_u64).encode())
            }
            ("state_call", "QuantumPowApi_mineable_topologies") => hex([0]),
            ("state_call", "QuantumPowApi_current_difficulty") => {
                hex((1_u32, -1000_i64, 100_u32).encode())
            }
            ("state_call", "MinerRegistryApi_participant_count_by_qblock") => hex(0_u32.encode()),
            _ => return Err(refused(&format!("fixture lacks {method} {first}"))),
        })
    }
}
struct Node {
    chain: Arc<Chain>,
    address: SocketAddr,
    server: ServerHandle,
}
impl Node {
    async fn start(finalized: u64) -> Result<Self, Box<dyn std::error::Error>> {
        Self::with(finalized, 2, (0, 0), "127.0.0.1:0").await
    }
    async fn with(
        finalized: u64,
        ahead: u64,
        (fork, forked_from): (u8, u64),
        address: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let server = ServerBuilder::default().build(address).await?;
        let address = server.local_addr()?;
        let chain = Arc::new(Chain {
            fork,
            forked_from,
            finalized: watch::channel(finalized).0,
            ahead,
            metadata: metadata()?,
        });
        let mut module = RpcModule::from_arc(chain.clone());
        for method in [
            "chain_getBlockHash",
            "chain_getFinalizedHead",
            "chain_getHeader",
            "state_call",
            "state_getKeysPaged",
            "state_getMetadata",
            "state_getRuntimeVersion",
            "state_getStorage",
            "state_getStorageHash",
            "system_health",
            "system_syncState",
        ] {
            let _ = module.register_method(method, move |params, chain, _| {
                let params = params.parse::<Option<Vec<Value>>>()?.unwrap_or_default();
                chain.answer(method, &params)
            })?;
        }
        for (subscribe, notification, unsubscribe, ahead) in [
            (
                "chain_subscribeNewHeads",
                "chain_newHead",
                "chain_unsubscribeNewHeads",
                ahead,
            ),
            (
                "chain_subscribeFinalizedHeads",
                "chain_finalizedHead",
                "chain_unsubscribeFinalizedHeads",
                0,
            ),
        ] {
            let _ = module.register_subscription(
                subscribe,
                notification,
                unsubscribe,
                move |_, pending, chain, _| async move {
                    let sink = pending.accept().await?;
                    if subscribe == "chain_subscribeNewHeads" && ahead == 0 {
                        sink.closed().await;
                        return Ok(());
                    }
                    let mut heads = chain.finalized.subscribe();
                    loop {
                        let height = *heads.borrow_and_update() + ahead;
                        let header = serde_json::value::to_raw_value(&chain.header(height))?;
                        sink.send(header).await?;
                        tokio::select! {
                            () = sink.closed() => return Ok::<(), SubscriptionError>(()),
                            _ = heads.changed() => {}
                        }
                    }
                },
            )?;
        }
        Ok(Self {
            chain,
            address,
            server: server.start(module),
        })
    }
    fn finalize(&self, height: u64) {
        let _ = self.chain.finalized.send_replace(height);
    }
    async fn stop(&self) -> TestResult {
        self.server.stop()?;
        self.server.clone().stopped().await;
        Ok(())
    }
}

struct Running {
    store: Arc<Store>,
    progress: watch::Receiver<Progress>,
    cancellation: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), IndexerError>>,
    _directory: tempfile::TempDir,
}
impl Running {
    async fn start(
        nodes: &[&Node],
        head_timeout: Duration,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let store = Arc::new(
            Store::open(StoreConfig::Turso {
                path: directory.path().join("failover.db"),
            })
            .await?,
        );
        store.bind_network(&model_hash(hash(0)), &[]).await?;
        let endpoints = nodes
            .iter()
            .map(|node| format!("ws://{}", node.address))
            .collect();
        let chain = Arc::new(ChainReader::with_endpoints(endpoints, hash(0)));
        let (mut indexer, progress) = Indexer::new(store.clone(), chain);
        indexer.head_timeout = head_timeout;
        let calm = SyncStateInfo {
            is_syncing: false,
            peers: 3,
            current_block: None,
            highest_block: None,
        };
        // Backfill starts only after ten calm samples, one each second.
        for _ in 0..sync_gate::RESUME_HYSTERESIS {
            let _ =
                indexer
                    .sync_gate
                    .lock()
                    .await
                    .evaluate(&calm, 0, 0, sync_gate::Sample::default());
        }
        let cancellation = CancellationToken::new();
        let stop = cancellation.clone();
        Ok(Self {
            store,
            progress,
            cancellation,
            task: tokio::spawn(async move { Box::pin(indexer.run(stop)).await }),
            _directory: directory,
        })
    }
    async fn wait(&mut self, ready: impl FnMut(&Progress) -> bool) -> TestResult {
        let result = tokio::time::timeout(PATIENCE, self.progress.wait_for(ready))
            .await
            .map(|progress| progress.map(|_| ()));
        match result {
            Ok(Ok(())) => Ok(()),
            result => Err(format!("{result:?}, progress {:?}", self.progress.borrow()).into()),
        }
    }
    async fn committed(&mut self, height: u64) -> TestResult {
        self.wait(|p| p.committed_height == Some(height)).await
    }
    /// Every height is indexed once the switch is over, with hashes from the indexed chain.
    async fn complete(&self, first: u64, last: u64) -> TestResult {
        tokio::time::timeout(PATIENCE, async {
            for domain in DOMAINS {
                let from = if domain == Indexable::Authorship {
                    first
                } else {
                    0
                };
                while !self
                    .store
                    .coverage(domain)
                    .await?
                    .is_some_and(|coverage| coverage.contains(from, last))
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            Ok::<(), StoreError>(())
        })
        .await
        .map_err(|_| "heights are missing after the switch")??;
        for block in self.store.retained_history(1000, 0).await? {
            if block.hash != model_hash(hash(block.height.to_u64()?)) {
                return Err(format!("height {} came from a fork", block.height).into());
            }
        }
        Ok(())
    }
    async fn stop(self) -> TestResult {
        self.cancellation.cancel();
        Ok(tokio::time::timeout(PATIENCE, self.task).await???)
    }
    async fn failure(self) -> Result<IndexerError, Box<dyn std::error::Error>> {
        match tokio::time::timeout(PATIENCE, self.task).await?? {
            Ok(()) => Err("the indexer stopped without an error".into()),
            Err(error) => Ok(error),
        }
    }
}

#[tokio::test]
async fn moves_on_when_the_validator_goes_away_and_misses_no_height() -> TestResult {
    let (first, second) = (Node::start(10).await?, Node::start(15).await?);
    let mut running = Running::start(&[&first, &second], HEAD_TIMEOUT).await?;
    running.committed(10).await?;
    first.finalize(12);
    running.committed(12).await?;
    first.stop().await?;
    running.committed(15).await?;
    second.finalize(16);
    running.committed(16).await?;
    running.complete(10, 16).await?;
    running.stop().await
}
#[tokio::test]
async fn moves_on_when_the_validator_stops_finalizing() -> TestResult {
    let (frozen, second) = (Node::start(10).await?, Node::start(12).await?);
    let mut running = Running::start(&[&frozen, &second], Duration::from_secs(2)).await?;
    running.committed(10).await?;
    running.committed(12).await?;
    running.complete(10, 12).await?;
    running.stop().await
}
#[tokio::test]
async fn returns_to_the_only_validator() -> TestResult {
    let node = Node::start(10).await?;
    let mut running = Running::start(&[&node], HEAD_TIMEOUT).await?;
    running.committed(10).await?;
    node.stop().await?;
    running.wait(|p| !p.connected).await?;
    let _restarted = Node::with(12, 2, (0, 0), &node.address.to_string()).await?;
    running.committed(12).await?;
    running.complete(10, 12).await?;
    running.stop().await
}
#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "test assertions report which chain was indexed"
)]
async fn passes_over_a_validator_on_another_chain() -> TestResult {
    let first = Node::start(10).await?;
    let foreign = Node::with(50, 2, (9, 0), "127.0.0.1:0").await?;
    let third = Node::start(13).await?;
    let mut running = Running::start(&[&first, &foreign, &third], HEAD_TIMEOUT).await?;
    running.committed(10).await?;
    first.stop().await?;
    running.committed(13).await?;
    assert_eq!(running.progress.borrow().finalized_height, Some(13));
    running.complete(10, 13).await?;
    running.stop().await
}
#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "test assertions report which failures stop the indexer"
)]
async fn stops_only_when_every_validator_is_on_another_chain() -> TestResult {
    let foreign = Node::with(50, 2, (9, 0), "127.0.0.1:0").await?;
    let other = Node::with(60, 2, (8, 0), "127.0.0.1:0").await?;
    let error = Running::start(&[&foreign, &other], HEAD_TIMEOUT)
        .await?
        .failure()
        .await?;
    assert!(
        matches!(
            error,
            IndexerError::Chain(ChainError::GenesisMismatch { .. })
        ),
        "{error}"
    );
    // A validator that is down can still be the right one, wherever it is in the list.
    let down = Node::start(10).await?;
    down.stop().await?;
    for nodes in [[&foreign, &down], [&down, &foreign]] {
        let mut running = Running::start(&nodes, HEAD_TIMEOUT).await?;
        running.wait(|p| p.last_error.is_some()).await?;
        running.stop().await?;
    }
    Ok(())
}
#[tokio::test]
async fn waits_for_a_validator_that_is_behind() -> TestResult {
    let (first, behind) = (Node::start(20).await?, Node::start(21).await?);
    let mut running = Running::start(&[&first, &behind], HEAD_TIMEOUT).await?;
    running.committed(20).await?;
    // The jump leaves 21 through 23 to backfill, and the second node lacks most of them.
    first.finalize(24);
    running.committed(24).await?;
    first.stop().await?;
    running
        .wait(|p| {
            p.last_error
                .as_ref()
                .is_some_and(|error| error.contains("validator is behind"))
        })
        .await?;
    behind.finalize(25);
    running.committed(25).await?;
    running.complete(20, 25).await?;
    running.stop().await
}
#[tokio::test]
async fn forgets_the_best_block_of_the_previous_validator() -> TestResult {
    let first = Node::with(10, 5, (0, 0), "127.0.0.1:0").await?;
    let second = Node::with(11, 0, (0, 0), "127.0.0.1:0").await?;
    let mut running = Running::start(&[&first, &second], HEAD_TIMEOUT).await?;
    running.wait(|p| p.best_height == Some(15)).await?;
    running.committed(10).await?;
    first.stop().await?;
    running.committed(11).await?;
    // The chain summary looks up the best block, which the second node does not have at 15.
    tokio::time::timeout(PATIENCE, async {
        while running
            .store
            .get_chain_head()
            .await?
            .is_none_or(|head| head.best_block_number != 11_u64.into())
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), StoreError>(())
    })
    .await??;
    running.complete(10, 11).await?;
    running.stop().await
}
#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "test assertions report conflicting history"
)]
async fn stops_when_the_next_validator_finalized_other_history() -> TestResult {
    let first = Node::start(10).await?;
    let conflicting = Node::with(15, 2, (9, 5), "127.0.0.1:0").await?;
    let mut running = Running::start(&[&first, &conflicting], HEAD_TIMEOUT).await?;
    running.committed(10).await?;
    first.stop().await?;
    let error = running.failure().await?;
    assert!(
        matches!(&error, IndexerError::Store(StoreError::ConflictingHistory(height)) if height == "10"),
        "{error}"
    );
    Ok(())
}
