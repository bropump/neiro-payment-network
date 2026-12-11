"""CI check for the documented payment preset; Python 3.11+, no packages."""
from pathlib import Path
import hashlib
import json
import re
import tomllib

root = Path(__file__).resolve().parent.parent
base = root / "examples" / "operator"
lock = json.loads((base / "kora-release.json").read_text())
assert re.fullmatch(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9.]+)?", lock["version"])
assert lock["schema_version"] == 2
assert (lock["channel"], lock["tag"]) in {("main", "edge"), ("stable", "v" + lock["version"])}
assert re.fullmatch(r"[0-9a-f]{40}", lock["upstream_commit"])
assert lock["image_tag"] == (lock["tag"] if lock["channel"] == "stable" else lock["upstream_commit"][:7])
assert re.fullmatch(r"ghcr\.io/solana-foundation/kora@sha256:[0-9a-f]{64}", lock["image"])
assert set(lock["config_sha256"]) == {"kora.toml", "signers.toml"}, "Both reviewed TOML hashes are required"
for name, expected in lock["config_sha256"].items():
    assert name in {"kora.toml", "signers.toml"}
    assert re.fullmatch(r"[0-9a-f]{64}", expected), "Invalid reviewed config hash"
    assert hashlib.sha256((base / name).read_bytes()).hexdigest() == expected, name + " differs from the reviewed configuration"

config = tomllib.loads((base / "kora.toml").read_text())
signers = tomllib.loads((base / "signers.toml").read_text())
assert config["kora"]["rate_limit"] == 10
assert config["kora"]["global_rate_limit"] == 10
assert config["kora"]["plugins"]["enabled"] == []
v = config["validation"]
assert v["max_priority_fee_lamports"] == 100000
assert v["token_2022"]["transfer_hook_policy"] == "deny_all"
neiro = "CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump"
assert v["allowed_tokens"] == [neiro]
assert v["allowed_spl_paid_tokens"] == [neiro]
assert v["price_source"] == "Jupiter"
assert v["price"] == {"type": "margin", "margin": 0.5}
assert v["max_allowed_lamports"] == 250_000_000
assert v["max_signatures"] == 10
assert v["allowed_programs"] == "All"
policy = v["fee_payer_policy"]
assert policy["system"]["allow_create_account"] is True
assert policy["system"]["allow_transfer"] is True
assert v["token_2022"]["allow_token_metadata_instructions"] is True
assert all(value is False for name, value in policy["system"].items() if name not in {"allow_create_account", "allow_transfer", "nonce"})
assert all(value is False for value in policy["system"]["nonce"].values())
for kind in ["spl_token", "token_2022", "alt"]:
    assert all(value is False for value in policy[kind].values())
methods = config["kora"]["enabled_methods"]
for method in ["estimate_transaction_fee", "sign_and_send_transaction", "get_config", "get_payer_signer", "get_blockhash"]:
    assert methods[method] is True
assert methods["sign_transaction"] is True
assert signers["signers"] == [{"name": "neiro-provider", "type": "memory", "private_key_env": "KORA_PRIVATE_KEY"}]
assert signers["signer_pool"]["strategy"] == "round_robin"
print("PASS: NEIRO payment defaults, signer template and official main image pin")
