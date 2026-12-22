# soroban-forge-deploy

`soroban-forge deploy` — builds arguments and deploys compiled Soroban contract WASM files to Stellar networks (`testnet`, `mainnet`, or custom RPCs).

## Features

- **Testnet/futurenet auto-funding**: Detects unfunded testnet or futurenet source identities before submission, offering friendbot funding interactively or automatically via `--fund` using the matching friendbot.
- **Offline protection**: Prevents accidental network submissions and friendbot calls under `--offline`.
- **Dry-run support**: Inspect the exact command that would be run via `--dry-run`.

## Usage

```sh
# Deploy to testnet with auto-funding
soroban-forge deploy --network testnet --source alice --fund

# Deploy to futurenet with auto-funding
soroban-forge deploy --network futurenet --source alice --fund

# Dry run deployment
soroban-forge deploy --network testnet --source alice --dry-run
```
