# nft-rental

An NFT (non-fungible token) smart contract for Stellar/Soroban, generated with [soroban-forge](https://github.com/soroban-forge-labs/soroban-forge).

Includes per-token metadata URIs, admin-gated minting, token transfers, and burning.

## Commands

```sh
# Run unit tests
cargo test

# Build the release WASM file
stellar contract build

# Deploy to Testnet
stellar contract deploy \
  --wasm target/wasm32v1-none/release/nft_rental.wasm \
  --source <your-identity> \
  --network testnet
```

## Security

This template is a starting point, not audited code. See [security-considerations.md](https://github.com/soroban-forge-labs/soroban-forge/blob/main/docs/security-considerations.md) for what it does and does not protect against.
