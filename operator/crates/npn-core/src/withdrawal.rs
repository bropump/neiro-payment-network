//! Locally constructed transfers with an exact owner-reviewed message.
use crate::operator_signer::{OperatorSigner, OperatorSigning};
use crate::{
    config::NEIRO_MINT,
    owner_auth::OwnerAuthorizer,
    register::neiro_ata,
    rpc::OperatorRpcRoute,
    swap::{
        mainnet, parse_amount, read_receipt, receipt_status, save_receipt, send_once, simulate,
        units, SwapStatus,
    },
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{
    account::Account,
    hash::Hash,
    message::{Message, VersionedMessage},
    pubkey::Pubkey,
    signature::Signature,
};
use std::{
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Asset {
    Sol,
    Neiro,
}
impl Asset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sol => "SOL",
            Self::Neiro => "NEIRO",
        }
    }
    fn decimals(self) -> u32 {
        match self {
            Self::Sol => 9,
            Self::Neiro => 6,
        }
    }
    pub fn format(self, raw: u64) -> String {
        format!("{} {}", units(raw, self.decimals()), self.label())
    }
    pub fn amount(self, text: &str) -> Result<u64> {
        parse_amount(text, self.decimals() as usize, self.label())
    }
}

#[derive(Clone, Debug)]
pub struct WithdrawalReview {
    asset: Asset,
    recipient: Pubkey,
    amount: u64,
    fee: u64,
    rent: u64,
    sol_after: u64,
    owner: Pubkey,
    message: Message,
    expiry: u64,
    created: Instant,
}
pub struct ApprovedWithdrawal(WithdrawalReview);
impl WithdrawalReview {
    pub fn asset(&self) -> Asset {
        self.asset
    }
    pub fn recipient(&self) -> Pubkey {
        self.recipient
    }
    pub fn amount(&self) -> u64 {
        self.amount
    }
    pub fn fee(&self) -> u64 {
        self.fee
    }
    pub fn rent(&self) -> u64 {
        self.rent
    }
    pub fn sol_after(&self) -> u64 {
        self.sol_after
    }
    pub fn approve(self, auth: &dyn OwnerAuthorizer) -> Result<ApprovedWithdrawal> {
        ensure!(
            self.created.elapsed() < Duration::from_secs(60),
            "Review expired. Request a fresh review."
        );
        auth.authorize_withdrawal(&format!(
            "Withdraw {} to {}. Network fee {}. Recipient token-account rent {}.",
            self.asset.format(self.amount),
            self.recipient,
            Asset::Sol.format(self.fee),
            Asset::Sol.format(self.rent)
        ))?;
        Ok(ApprovedWithdrawal(self))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WithdrawalReceipt {
    pub asset: Asset,
    pub recipient: Pubkey,
    pub amount: u64,
    pub signature: Signature,
    pub status: SwapStatus,
    expiry: u64,
}

fn recipient_address(text: &str, owner: Pubkey) -> Result<Pubkey> {
    let dest = Pubkey::from_str(text.trim()).context("Enter a Solana mainnet wallet address.")?;
    ensure!(dest != owner && dest != Pubkey::default() && dest.is_on_curve(), "Enter a different wallet address. Program and token-account addresses cannot receive this withdrawal.");
    Ok(dest)
}

fn wallet_balance(account: Option<&Account>) -> Result<u64> {
    let Some(a) = account else {
        return Ok(0);
    };
    ensure!(!a.executable && a.owner == solana_system_interface::program::id() && a.data.is_empty(),
        "Enter a standard Solana wallet address. The address belongs to a program or token account.");
    Ok(a.lamports)
}
fn token_balance(account: &Account, expected_owner: Pubkey) -> Result<u64> {
    let data = &account.data;
    let mint = Pubkey::from_str(NEIRO_MINT)?;
    ensure!(
        !account.executable
            && account.owner == spl_token_interface::id()
            && data.len() == 165
            && data[..32] == mint.to_bytes()
            && data[32..64] == expected_owner.to_bytes()
            && data[108] == 1,
        "NEIRO token account has the wrong mint, owner or account state."
    );
    Ok(u64::from_le_bytes(data[64..72].try_into()?))
}

fn draft(
    owner: Pubkey,
    dest: Pubkey,
    block: Hash,
    asset: Asset,
    amount: u64,
    create_ata: bool,
) -> Result<Message> {
    let mut ix = Vec::new();
    if asset == Asset::Sol {
        ix.push(solana_system_interface::instruction::transfer(
            &owner, &dest, amount,
        ));
    } else {
        let mint = Pubkey::from_str(NEIRO_MINT)?;
        let token = spl_token_interface::id();
        if create_ata {
            ix.push(spl_associated_token_account_interface::instruction::create_associated_token_account_idempotent(&owner, &dest, &mint, &token));
        }
        ix.push(spl_token_interface::instruction::transfer_checked(
            &token,
            &neiro_ata(&owner),
            &mint,
            &neiro_ata(&dest),
            &owner,
            &[],
            amount,
            6,
        )?);
    }
    Ok(Message::new_with_blockhash(&ix, Some(&owner), &block))
}

#[derive(Clone)]
pub struct WithdrawalService {
    wallet: OperatorSigner,
    route: OperatorRpcRoute,
    journal: PathBuf,
    lock: Arc<tokio::sync::Mutex<()>>,
}
impl WithdrawalService {
    pub(crate) fn new(wallet: impl Into<OperatorSigner>, route: OperatorRpcRoute, dir: &Path) -> Self {
        let wallet = wallet.into();
        Self {
            journal: dir.join(format!("withdrawal-{}.json", wallet.pubkey())),
            wallet,
            route,
            lock: Default::default(),
        }
    }
    fn rpc(&self) -> Arc<RpcClient> {
        self.route.0.read().unwrap().clone()
    }
    pub fn last_receipt(&self) -> Result<Option<WithdrawalReceipt>> {
        read_receipt(&self.journal)
    }
    fn no_pending(&self) -> Result<()> {
        ensure!(
            !self
                .last_receipt()?
                .is_some_and(|r| r.status == SwapStatus::Pending),
            "Check the pending withdrawal receipt first."
        );
        Ok(())
    }
    /// None selects the full spendable balance after actual transaction costs.
    pub async fn review(
        &self,
        asset: Asset,
        recipient: &str,
        requested: Option<u64>,
    ) -> Result<WithdrawalReview> {
        self.no_pending()?;
        let owner = self.wallet.pubkey();
        let dest = recipient_address(recipient, owner)?;
        let rpc = self.rpc();
        mainnet(&rpc).await?;
        let mut keys = vec![owner, dest];
        if asset == Asset::Neiro {
            keys.extend([neiro_ata(&owner), neiro_ata(&dest)]);
        }
        let (accounts, (block, expiry), minimum) = tokio::try_join!(
            rpc.get_multiple_accounts_with_commitment(&keys, CommitmentConfig::confirmed()),
            rpc.get_latest_blockhash_with_commitment(CommitmentConfig::confirmed()),
            rpc.get_minimum_balance_for_rent_exemption(0)
        )
        .context("Could not read the wallet and current network fee.")?;
        let accounts = accounts.value;
        ensure!(
            accounts.len() == keys.len(),
            "RPC returned incomplete wallet balances."
        );
        let sol = wallet_balance(accounts[0].as_ref())?;
        let dest_sol = wallet_balance(accounts[1].as_ref())?;
        let mut neiro = 0;
        let mut rent = 0;
        let mut create = false;
        if asset == Asset::Neiro {
            neiro = token_balance(
                accounts[2]
                    .as_ref()
                    .context("This wallet has no NEIRO to withdraw.")?,
                owner,
            )?;
            if let Some(ata) = &accounts[3] {
                token_balance(ata, dest)?;
            } else {
                create = true;
                rent = rpc
                    .get_minimum_balance_for_rent_exemption(165)
                    .await
                    .context("Cannot read receiving token-account rent.")?;
                ensure!(rent > 0, "Invalid token-account rent.");
            }
        }
        let probe = draft(owner, dest, block, asset, requested.unwrap_or(1), create)?;
        let fee = rpc
            .get_fee_for_message(&probe)
            .await
            .context("Cannot determine the network fee.")?;
        ensure!(
            (1..=10_000).contains(&fee),
            "Unexpected network fee. Request a fresh review."
        );
        let spendable = sol
            .checked_sub(fee)
            .and_then(|v| v.checked_sub(rent))
            .context("More SOL is needed for the fee and receiving account rent.")?;
        let available = if asset == Asset::Sol {
            spendable
        } else {
            neiro
        };
        let amount = requested.unwrap_or(available);
        ensure!(
            amount > 0 && amount <= available,
            "Amount exceeds the spendable {} balance ({}).",
            asset.label(),
            asset.format(available)
        );
        let sol_after = if asset == Asset::Sol {
            spendable - amount
        } else {
            spendable
        };
        ensure!(
            sol_after == 0 || sol_after >= minimum,
            "Leave at least {} after fees, or withdraw all available SOL.",
            Asset::Sol.format(minimum)
        );
        ensure!(
            asset != Asset::Sol || dest_sol > 0 || amount >= minimum,
            "A new recipient needs at least {} on its first deposit.",
            Asset::Sol.format(minimum)
        );
        let message = draft(owner, dest, block, asset, amount, create)?;
        // For Max, check the exact serialized message that will be signed.
        if message != probe {
            ensure!(
                rpc.get_fee_for_message(&message)
                    .await
                    .context("Could not verify the exact fee.")?
                    == fee,
                "The fee changed. Request a fresh review."
            );
        }
        simulate(&rpc, &message, None).await?;
        Ok(WithdrawalReview {
            asset,
            recipient: dest,
            amount,
            fee,
            rent,
            sol_after,
            owner,
            message,
            expiry,
            created: Instant::now(),
        })
    }

    pub async fn submit(&self, approval: ApprovedWithdrawal) -> Result<WithdrawalReceipt> {
        let _guard = self.lock.lock().await;
        self.no_pending()?;
        let q = approval.0;
        ensure!(
            self.wallet.pubkey() == q.owner && q.created.elapsed() < Duration::from_secs(60),
            "Review expired or wallet changed."
        );
        let rpc = self.rpc();
        mainnet(&rpc).await?;
        simulate(&rpc, &q.message, None).await?;
        let height = rpc
            .get_block_height_with_commitment(CommitmentConfig::confirmed())
            .await
            .context("Cannot verify withdrawal expiry.")?;
        ensure!(
            height.saturating_add(5) < q.expiry && q.created.elapsed() < Duration::from_secs(60),
            "Review expired. Review again."
        );
        let tx = self.wallet.single(VersionedMessage::Legacy(q.message)).await?;
        let mut receipt = WithdrawalReceipt {
            asset: q.asset,
            recipient: q.recipient,
            amount: q.amount,
            signature: tx.signatures[0],
            status: SwapStatus::Pending,
            expiry: q.expiry,
        };
        save_receipt(&self.journal, &receipt)?;
        receipt.status = send_once(&rpc, &tx).await;
        if receipt.status != SwapStatus::Pending {
            save_receipt(&self.journal, &receipt)?;
        }
        Ok(receipt)
    }
    /// Reconcile the saved signature without submitting or authorizing another transaction.
    pub async fn wait_receipt(
        &self,
        confirmer: &crate::WsTransactionConfirmer,
        previously_submitted: bool,
    ) -> Result<Option<WithdrawalReceipt>> {
        let _guard = self.lock.lock().await;
        let Some(mut receipt) = self.last_receipt()? else {
            return Ok(None);
        };
        if receipt.status == SwapStatus::Pending {
            let rpc = crate::swap::receipt_rpc(&self.route);
            mainnet(&rpc).await?;
            receipt.status = crate::swap::wait_finalized(
                &rpc,
                confirmer,
                receipt.signature,
                receipt.expiry,
                previously_submitted,
            )
            .await?;
            if receipt.status != SwapStatus::Pending {
                save_receipt(&self.journal, &receipt)?;
            }
        }
        Ok(Some(receipt))
    }

    pub async fn check_receipt(&self) -> Result<Option<WithdrawalReceipt>> {
        let _guard = self.lock.lock().await;
        let Some(mut r) = self.last_receipt()? else {
            return Ok(None);
        };
        if r.status == SwapStatus::Pending {
            let rpc = self.rpc();
            mainnet(&rpc).await?;
            r.status = receipt_status(&rpc, r.signature, r.expiry).await?;
            if r.status != SwapStatus::Pending {
                save_receipt(&self.journal, &r)?;
            }
        }
        Ok(Some(r))
    }
}

#[cfg(test)]
mod tests {
    use solana_sdk::signature::{Keypair, Signer};
    use super::*;
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use serde_json::{json, Value};
    use solana_rpc_client::{
        api::{client_error::Result as RpcResult, request::RpcRequest},
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use std::sync::{Mutex, RwLock};
    const SOL: u64 = 3_000_000_000;
    const NEIRO: u64 = 1_234_567;
    const RENT: u64 = 2_039_280;
    #[derive(Default)]
    struct State {
        simulations: Vec<Vec<u8>>,
        sent: usize,
        finalized: bool,
        expired: bool,
        has_ata: bool,
        bad_recipient: bool,
    }
    struct Chain {
        owner: Pubkey,
        dest: Pubkey,
        state: Arc<Mutex<State>>,
    }
    fn account(program: Pubkey, lamports: u64, data: &[u8]) -> Value {
        json!({"owner":program.to_string(),"lamports":lamports,"executable":false,"rentEpoch":0,"data":[B64.encode(data),"base64"]})
    }
    fn token(owner: Pubkey) -> Value {
        let mut data = [0u8; 165];
        data[..32].copy_from_slice(NEIRO_MINT.parse::<Pubkey>().unwrap().as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&NEIRO.to_le_bytes());
        data[108] = 1;
        account(spl_token_interface::id(), RENT, &data)
    }
    #[async_trait::async_trait]
    impl RpcSender for Chain {
        async fn send(&self, req: RpcRequest, params: Value) -> RpcResult<Value> {
            let context = |value: Value| json!({"context":{"slot":123},"value":value});
            let mut s = self.state.lock().unwrap();
            Ok(match req {
                RpcRequest::GetGenesisHash => json!(crate::config::MAINNET_GENESIS),
                RpcRequest::GetMultipleAccounts => {
                    let keys = params[0].as_array().unwrap();
                    assert_eq!(keys[0], self.owner.to_string());
                    assert_eq!(keys[1], self.dest.to_string());
                    let mut a = vec![
                        account(Pubkey::default(), SOL, &[]),
                        if s.bad_recipient {
                            token(self.dest)
                        } else {
                            Value::Null
                        },
                    ];
                    if keys.len() == 4 {
                        assert_eq!(keys[2], neiro_ata(&self.owner).to_string());
                        assert_eq!(keys[3], neiro_ata(&self.dest).to_string());
                        a.push(token(self.owner));
                        a.push(if s.has_ata {
                            token(self.dest)
                        } else {
                            Value::Null
                        });
                    }
                    context(json!(a))
                }
                RpcRequest::GetLatestBlockhash => context(
                    json!({"blockhash":Hash::new_unique().to_string(),"lastValidBlockHeight":100}),
                ),
                RpcRequest::GetMinimumBalanceForRentExemption => {
                    if params[0] == 0 {
                        json!(890880)
                    } else {
                        json!(RENT)
                    }
                }
                RpcRequest::GetFeeForMessage => context(json!(5000)),
                RpcRequest::GetBlockHeight => {
                    if s.expired {
                        json!(101)
                    } else {
                        json!(50)
                    }
                }
                RpcRequest::SimulateTransaction => {
                    let wire = B64.decode(params[0].as_str().unwrap()).unwrap();
                    assert_eq!(wire[..65], [&[1u8][..], &[0; 64][..]].concat());
                    s.simulations.push(wire[65..].to_vec());
                    context(json!({"err":null}))
                }
                RpcRequest::SendTransaction => {
                    let wire = B64.decode(params[0].as_str().unwrap()).unwrap();
                    assert_eq!(params[1]["skipPreflight"], false);
                    let sig = Signature::try_from(&wire[1..65]).unwrap();
                    assert!(sig.verify(self.owner.as_ref(), &wire[65..]));
                    assert_eq!(&wire[65..], s.simulations.last().unwrap());
                    s.sent += 1;
                    return Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into());
                }
                RpcRequest::GetSignatureStatuses => {
                    assert_eq!(params[1]["searchTransactionHistory"], true);
                    if s.finalized {
                        context(
                            json!([{"slot":100,"confirmations":null,"status":{"Ok":null},"err":null,"confirmationStatus":"finalized"}]),
                        )
                    } else {
                        context(json!([null]))
                    }
                }
                _ => panic!("Unexpected test RPC {req:?}"),
            })
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            Default::default()
        }
        fn url(&self) -> String {
            "mock://withdrawal".into()
        }
    }
    struct Auth(bool, Pubkey);
    impl OwnerAuthorizer for Auth {
        fn authorize(&self, reason: &str) -> std::result::Result<(), crate::OwnerAuthError> {
            assert!(reason.contains(&self.1.to_string()) && reason.contains("Network fee"));
            if self.0 {
                Ok(())
            } else {
                Err(crate::OwnerAuthError::Cancelled)
            }
        }
    }
    fn fixture() -> (
        tempfile::TempDir,
        WithdrawalService,
        Pubkey,
        Arc<Mutex<State>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let k = Arc::new(Keypair::new());
        let dest = Keypair::new().pubkey();
        let state = Arc::new(Mutex::new(State::default()));
        let sender = Chain {
            owner: k.pubkey(),
            dest,
            state: state.clone(),
        };
        let rpc = RpcClient::new_sender(
            sender,
            RpcClientConfig::with_commitment(CommitmentConfig::confirmed()),
        );
        let svc = WithdrawalService::new(
            k,
            OperatorRpcRoute(Arc::new(RwLock::new(Arc::new(rpc)))),
            dir.path(),
        );
        (dir, svc, dest, state)
    }
    #[tokio::test]
    async fn review_exact_spl_transfer_rent_approval_and_reconcile_lost_response() {
        let (_dir, svc, dest, state) = fixture();
        assert!(svc
            .review(Asset::Neiro, &dest.to_string(), Some(NEIRO + 1))
            .await
            .is_err());
        let q = svc
            .review(Asset::Neiro, &dest.to_string(), None)
            .await
            .unwrap();
        assert_eq!((q.amount, q.fee, q.rent), (NEIRO, 5000, RENT));
        assert_eq!(q.message.instructions.len(), 2);
        let ix = &q.message.instructions[1];
        assert_eq!(
            q.message.account_keys[ix.program_id_index as usize],
            spl_token_interface::id()
        );
        assert_eq!(
            q.message.account_keys[ix.accounts[2] as usize],
            neiro_ata(&dest)
        );
        assert_eq!(
            ix.data,
            [vec![12], NEIRO.to_le_bytes().to_vec(), vec![6]].concat()
        );
        let reviewed = q.message.serialize();
        assert!(q.clone().approve(&Auth(false, dest)).is_err());
        assert_eq!(state.lock().unwrap().sent, 0);
        let r = svc
            .submit(q.approve(&Auth(true, dest)).unwrap())
            .await
            .unwrap();
        assert_eq!(state.lock().unwrap().simulations.last().unwrap(), &reviewed);
        assert_eq!(svc.last_receipt().unwrap().unwrap().signature, r.signature);
        assert!(svc
            .review(Asset::Sol, &dest.to_string(), None)
            .await
            .is_err());
        state.lock().unwrap().finalized = true;
        assert_eq!(
            svc.check_receipt().await.unwrap().unwrap().status,
            SwapStatus::Finalized
        );
        state.lock().unwrap().has_ata = true;
        let q = svc
            .review(Asset::Neiro, &dest.to_string(), Some(1))
            .await
            .unwrap();
        assert_eq!((q.message.instructions.len(), q.rent), (1, 0));
        assert_eq!(state.lock().unwrap().sent, 1);
    }
    #[tokio::test]
    async fn max_sol_and_invalid_destinations_expiry_never_sign() {
        let (_dir, svc, dest, state) = fixture();
        for bad in [
            svc.wallet.pubkey().to_string(),
            Pubkey::default().to_string(),
            neiro_ata(&dest).to_string(),
            "not an address".into(),
        ] {
            assert!(svc.review(Asset::Sol, &bad, None).await.is_err());
        }
        state.lock().unwrap().bad_recipient = true;
        assert!(svc
            .review(Asset::Sol, &dest.to_string(), None)
            .await
            .is_err());
        state.lock().unwrap().bad_recipient = false;
        for amount in [0, 1, SOL, SOL - 5001] {
            assert!(svc
                .review(Asset::Sol, &dest.to_string(), Some(amount))
                .await
                .is_err());
        }
        let q = svc
            .review(Asset::Sol, &dest.to_string(), None)
            .await
            .unwrap();
        assert_eq!((q.amount, q.sol_after, q.rent), (SOL - 5000, 0, 0));
        assert_eq!(q.message.instructions.len(), 1);
        assert_eq!(
            q.message.account_keys[q.message.instructions[0].accounts[1] as usize],
            dest
        );
        state.lock().unwrap().expired = true;
        assert!(svc
            .submit(q.approve(&Auth(true, dest)).unwrap())
            .await
            .is_err());
        assert_eq!(state.lock().unwrap().sent, 0);
        assert!(svc.last_receipt().unwrap().is_none());
    }
}
