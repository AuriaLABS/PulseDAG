//! Hybrid wallet for a local GD-08 study node (PQ-05, #1601, #1466).
//!
//! The network identity is compiled in and a node is only reached on a loopback address.
//! Passwords and recovery words are read from standard input, never from arguments.
//! Signing and sending are separate: a signed file can be sent again without paying twice.

use std::{
    collections::HashMap,
    error::Error,
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use pulsedag_core::{pow_v3::K32_SETTLEMENT_CHAIN, types::Utxo, ChainBindingV3};
use pulsedag_wallet::{
    create_wallet_hybrid_backup_verification_receipt, export_watch_only_manifest_hybrid,
    format_pdg_atoms_v3, gd08_address, load_wallet_hybrid_backup_verification_receipt,
    parse_pdg_decimal_v3, persist_wallet_hybrid_backup_verification_receipt,
    prove_wallet_recovery_material, sign_gd08_payment,
    verify_wallet_hybrid_backup_verification_receipt, Gd08Key, Gd08Payment, Gd08SignedSpend,
    SecretString, WalletDerivationBranch, WalletKeystoreFile, WalletSession, WalletSessionIdentity,
    WalletUnlockPolicy, WalletWatchOnlyScope,
};
use reqwest::{redirect::Policy, Client, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

const USAGE: &str = "usage: pulsedag-wallet-gd08 COMMAND [--option VALUE]...
  address        --keystore FILE [--account N] [--index N]
  verify-backup  --keystore FILE
  balance        --address ADDRESS --node http://LOOPBACK_IP:PORT
  sign           --keystore FILE [--account N] [--index N] --to ADDRESS
                 --amount-pdg DECIMAL --fee-pdg DECIMAL --node URL --out NEW_FILE
  send           --spend FILE --node URL
The password is the first line of standard input. verify-backup also reads the recovery
words and an optional BIP-39 passphrase.";
/// Independent pin from docs/fixtures/pulsehash_v1_1_k32_settlement.json.
const GENESIS: &str = "2f37698e62394c0a894b9613825aa2a2961c2d8a54c9f1a02461c274711fb73f";
/// A node lists up to 1,000 coins.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// A canonical spend has at most 64 inputs of about 11 KB in hex each.
const MAX_SPEND_FILE_BYTES: u64 = 4 * 1024 * 1024;

type CliResult<T> = Result<T, Box<dyn Error>>;

fn refuse<T>(message: impl Into<String>) -> CliResult<T> {
    Err(io::Error::new(io::ErrorKind::InvalidInput, message.into()).into())
}

struct Options(HashMap<String, String>);

impl Options {
    fn parse(mut args: impl Iterator<Item = String>, allowed: &[&str]) -> CliResult<Self> {
        let mut options = HashMap::new();
        while let Some(flag) = args.next() {
            let Some(name) = flag
                .strip_prefix("--")
                .filter(|name| allowed.contains(name))
            else {
                return refuse(format!("unexpected argument\n{USAGE}"));
            };
            let Some(value) = args.next().filter(|value| !value.starts_with("--")) else {
                return refuse(format!("missing value for --{name}"));
            };
            if options.insert(name.to_owned(), value).is_some() {
                return refuse(format!("duplicate option --{name}"));
            }
        }
        Ok(Self(options))
    }

    fn get(&self, name: &str) -> CliResult<&str> {
        match self.0.get(name) {
            Some(value) => Ok(value),
            None => refuse(format!("missing required option --{name}")),
        }
    }

    fn number(&self, name: &str) -> CliResult<u32> {
        match self.0.get(name).map(|value| value.parse()) {
            None => Ok(0),
            Some(Ok(value)) => Ok(value),
            Some(Err(_)) => refuse(format!("--{name} must be an unsigned 32-bit integer")),
        }
    }

    fn atoms(&self, name: &str) -> CliResult<u64> {
        parse_pdg_decimal_v3(self.get(name)?).or_else(|error| refuse(format!("--{name}: {error}")))
    }

    fn key(&self) -> CliResult<Gd08Key> {
        Ok(Gd08Key {
            account: self.number("account")?,
            branch: WalletDerivationBranch::Receive,
            index: self.number("index")?,
        })
    }
}

fn read_secret(input: &mut impl BufRead) -> CliResult<Option<SecretString>> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    line.truncate(line.trim_end_matches(['\r', '\n']).len());
    Ok((!line.is_empty()).then(|| SecretString::new(line)))
}

fn read_required(input: &mut impl BufRead, what: &str) -> CliResult<SecretString> {
    match read_secret(input)? {
        Some(secret) => Ok(secret),
        None => refuse(format!("{what} must be supplied on standard input")),
    }
}

fn unlock(
    path: &Path,
    input: &mut impl BufRead,
) -> CliResult<(WalletSession, WalletSessionIdentity)> {
    let keystore = WalletKeystoreFile::try_acquire(path)?;
    let password = read_required(input, "the wallet password")?;
    let minute = Duration::from_secs(60);
    let mut session = WalletSession::new(WalletUnlockPolicy::new(minute, 1, minute)?)?;
    let Some(identity) = session.unlock(&keystore, &password)?.identity else {
        return refuse("the wallet session has no authenticated identity");
    };
    if identity.chain_id != K32_SETTLEMENT_CHAIN {
        return refuse(format!(
            "this wallet belongs to chain {}, not to the study chain {K32_SETTLEMENT_CHAIN}",
            identity.chain_id
        ));
    }
    Ok((session, identity))
}

/// The first hybrid key of the wallet, which signs its backup receipt.
const ANCHOR: Gd08Key = Gd08Key {
    account: 0,
    branch: WalletDerivationBranch::Receive,
    index: 0,
};

fn verify_backup(path: &Path, input: &mut impl BufRead) -> CliResult<Value> {
    let (session, identity) = unlock(path, input)?;
    let words = read_required(input, "the recovery words")?;
    let passphrase = read_secret(input)?;
    let proof = prove_wallet_recovery_material(&identity, &words, passphrase.as_ref())?;
    let manifest =
        export_watch_only_manifest_hybrid(&session, WalletWatchOnlyScope::new(0, 1, 0)?)?;
    let receipt = create_wallet_hybrid_backup_verification_receipt(&session, &manifest, &proof)?;
    let path = persist_wallet_hybrid_backup_verification_receipt(path, &receipt)?;
    Ok(json!({ "verified": true, "receipt": path }))
}

fn require_backup(
    path: &Path,
    session: &WalletSession,
    identity: &WalletSessionIdentity,
) -> CliResult<()> {
    load_wallet_hybrid_backup_verification_receipt(path)
        .and_then(|receipt| {
            let anchor = gd08_address(session, ANCHOR)?;
            verify_wallet_hybrid_backup_verification_receipt(&receipt, identity, &anchor)
        })
        .or_else(|error| refuse(format!("run verify-backup before spending: {error}")))
}

struct Node {
    client: Client,
    base: Url,
}

#[derive(Deserialize)]
struct Status {
    chain_id: String,
    genesis: String,
}

#[derive(Deserialize)]
struct Coins {
    count: usize,
    total: u64,
    coins: Vec<Utxo>,
}

impl Node {
    /// Fails unless the node serves this network.
    async fn connect(url: &str) -> CliResult<Self> {
        let base = Url::parse(url)?;
        let loopback = base.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        if base.scheme() != "http" || !loopback || base.path() != "/" {
            return refuse("--node must be http://LOOPBACK_IP:PORT");
        }
        let node = Self {
            // A proxy from the environment must not see the requests.
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
            base,
        };
        let status: Status = node.get("status").await?;
        if status.chain_id != K32_SETTLEMENT_CHAIN || status.genesis != GENESIS {
            return refuse("the node serves another network");
        }
        Ok(node)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> CliResult<T> {
        let answer = self.client.get(self.base.join(path)?).send().await?;
        let (status, body) = read_answer(answer).await?;
        if status != StatusCode::OK {
            return refuse(format!("the node answered {status}"));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    async fn coins(&self, address: &str) -> CliResult<Coins> {
        if !address.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return refuse("invalid address");
        }
        self.get(&format!("coins/{address}")).await
    }
}

async fn read_answer(mut answer: Response) -> CliResult<(StatusCode, Vec<u8>)> {
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return refuse("the node's answer is too long");
        }
        body.extend_from_slice(&chunk);
    }
    Ok((answer.status(), body))
}

async fn balance(options: &Options) -> CliResult<Value> {
    let node = Node::connect(options.get("node")?).await?;
    let address = options.get("address")?;
    let coins = node.coins(address).await?;
    Ok(json!({
        "address": address,
        "spendable_pdg": format_pdg_atoms_v3(coins.total),
        "coins": coins.count,
    }))
}

async fn sign(options: &Options, input: &mut impl BufRead) -> CliResult<Value> {
    let path = Path::new(options.get("keystore")?);
    let key = options.key()?;
    let payment = Gd08Payment {
        to: options.get("to")?.to_owned(),
        amount: options.atoms("amount-pdg")?,
        fee: options.atoms("fee-pdg")?,
    };
    let out = PathBuf::from(options.get("out")?);
    let node = Node::connect(options.get("node")?).await?;
    let (session, identity) = unlock(path, input)?;
    require_backup(path, &session, &identity)?;
    let coins = node.coins(&gd08_address(&session, key)?).await?;
    let genesis: [u8; 32] = hex::decode(GENESIS)?
        .try_into()
        .map_err(|_| "invalid genesis pin")?;
    let binding = ChainBindingV3::new(K32_SETTLEMENT_CHAIN, genesis)?;
    let spend = sign_gd08_payment(&session, &binding, key, &coins.coins, &payment)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(&out)?;
    file.write_all(&serde_json::to_vec_pretty(&spend)?)?;
    file.sync_all()?;
    Ok(json!({
        "txid": spend.txid,
        "from": spend.from,
        "to": spend.to,
        "amount_pdg": format_pdg_atoms_v3(spend.amount),
        "fee_pdg": format_pdg_atoms_v3(spend.fee),
        "change_pdg": format_pdg_atoms_v3(spend.change),
        "file": out,
        "sent": false,
    }))
}

async fn send(options: &Options) -> CliResult<Value> {
    let path = Path::new(options.get("spend")?);
    if fs::metadata(path)?.len() > MAX_SPEND_FILE_BYTES {
        return refuse("the spend file is too long");
    }
    let spend: Gd08SignedSpend = serde_json::from_slice(&fs::read(path)?)?;
    let node = Node::connect(options.get("node")?).await?;
    let answer = node
        .client
        .post(node.base.join("spends")?)
        .header("content-type", "application/octet-stream")
        .body(hex::decode(&spend.wire)?)
        .send()
        .await?;
    let (status, body) = read_answer(answer).await?;
    let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
    if status != StatusCode::ACCEPTED {
        let reason = answer["error"].as_str().unwrap_or("no reason given");
        return refuse(format!("the node answered {status}: {reason}"));
    }
    if answer["txid"] != spend.txid {
        return refuse("the node accepted a transaction other than the one described in the file");
    }
    Ok(json!({ "txid": spend.txid, "state": "waiting for a block" }))
}

async fn run(mut args: impl Iterator<Item = String>, input: &mut impl BufRead) -> CliResult<Value> {
    let command = args.next().unwrap_or_default();
    let allowed: &[&str] = match command.as_str() {
        "address" => &["keystore", "account", "index"],
        "verify-backup" => &["keystore"],
        "balance" => &["address", "node"],
        "sign" => &[
            "keystore",
            "account",
            "index",
            "to",
            "amount-pdg",
            "fee-pdg",
            "node",
            "out",
        ],
        "send" => &["spend", "node"],
        _ => return refuse(USAGE),
    };
    let options = Options::parse(args, allowed)?;
    match command.as_str() {
        "address" => {
            let key = options.key()?;
            let (session, _) = unlock(Path::new(options.get("keystore")?), input)?;
            Ok(json!({
                "chain_id": K32_SETTLEMENT_CHAIN,
                "account": key.account,
                "index": key.index,
                "address": gd08_address(&session, key)?,
            }))
        }
        "verify-backup" => verify_backup(Path::new(options.get("keystore")?), input),
        "balance" => balance(&options).await,
        "sign" => sign(&options, input).await,
        _ => send(&options).await,
    }
}

#[tokio::main]
async fn main() {
    let result = run(std::env::args().skip(1), &mut io::stdin().lock()).await;
    match result {
        Ok(output) => println!("{output:#}"),
        Err(error) => {
            eprintln!("pulsedag-wallet-gd08: {error}");
            std::process::exit(1);
        }
    }
}
