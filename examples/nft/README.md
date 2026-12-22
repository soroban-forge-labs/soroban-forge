# nft

An NFT (non-fungible token) smart contract for Stellar/Soroban, generated with [soroban-forge](https://github.com/soroban-forge-labs/soroban-forge).

Includes per-token metadata URIs, admin-gated minting, token transfers, and burning.

## Events

Each event is a `#[contractevent]` struct, so the schema appears in the
contract spec. Addresses are topics; the token id is data.

| Event | Topics | Data |
| --- | --- | --- |
| `Mint` | `admin`, `to` | `token_id: u32` |
| `Transfer` | `from`, `to` | `token_id: u32` |
| `Burn` | `from` | `token_id: u32` |
| `Approve` | `owner`, `approved` | `token_id: u32` |
| `ApprovalForAll` | `owner`, `operator` | `approved: bool` |

## Commands

```sh
# Run unit tests
cargo test

# Build the release WASM file
stellar contract build

# Deploy to Testnet
stellar contract deploy \
  --wasm target/wasm32v1-none/release/nft.wasm \
  --source <your-identity> \
  --network testnet
```

## Security

This template is a starting point, not audited code. See [security-considerations.md](https://github.com/soroban-forge-labs/soroban-forge/blob/main/docs/security-considerations.md) for what it does and does not protect against.
