# Contract templates

Each subdirectory is a template consumable by `soroban-forge new --template <name>`.
Owned by Module 2 (scaffolding) — see [`crates/scaffold`](../crates/scaffold)
for the template format and how to add a new one.

- `access-control` — role-based access control: grant/revoke/has-role with an
  admin role that administers other roles
- `allowlist-token` — allowlist-gated token with admin-managed transfer restrictions
- `amm` — constant-product AMM / liquidity pool
- `atomic-swap` — atomic two-party token swap
- `cross-contract` — two-contract workspace demonstrating cross-contract calls with authorization
- `crowdfund` — escrow/deadline crowdfunding example
- `dutch-auction` — descending-price auction with linear price decay
- `english-auction` — ascending-bid auction with seller settlement
- `escrow` — token escrow with approval or timeout-based refund
- `faucet` — token faucet with per-address cooldown
- `flash-loan` — uncollateralized single-transaction loan repaid via a borrower callback
- `governance` — DAO governance with one-member-one-vote and quorum
- `hello-world` — minimal greeter contract
- `lottery` — randomized lottery with ticket purchases and prize draws
- `merkle-airdrop` — one-claim-per-address airdrop verified against a merkle root
- `multi-token` — multi-token (ERC-1155-style) contract managing many token ids with per-id, per-owner balances
- `multisig` — M-of-N multisig account contract
- `nft` — non-fungible token with metadata, minting and burning
- `nft-marketplace` — NFT marketplace for listing, buying, and cancelling sales with configurable treasury fees
- `oracle-consumer` — consumes price data from an external oracle (e.g. Reflector)
- `pausable` — admin-controlled circuit breaker gating guarded entrypoints
- `payment-splitter` — splits received funds between payees by fixed shares
- `prediction-market` — binary outcome market with oracle resolution and parimutuel payouts
- `soulbound` — soulbound (non-transferable) token contract
- `staking` — proportional reward staking with O(1) `acc_reward_per_share` accumulator
- `storage-migration` — storage layout migration from v1 to v2 with version-marker pattern
- `streaming` — streams tokens linearly over time with cancel support
- `subscription` — recurring payment charged once per elapsed interval
- `timelock` — timelock controller for delayed execution and cancellation of queued calls
- `token` — SEP-41 fungible token (`soroban_sdk::token::TokenInterface`)
- `upgradeable` — admin-gated upgradeable contract (`update_current_contract_wasm`)
- `vesting` — token vesting with cliff + linear release schedule
- `wrapped-asset` — 1:1 wrapper token minted on deposit, burned on withdraw
- `yield-vault` — ERC4626-style yield vault with proportional shares and vault-favoured rounding

Manifests are shipped as `Cargo.toml.hbs` so cargo doesn't treat these
directories as packages; the `.hbs` suffix is stripped when a project is
generated.

Each template also carries a `template.toml` (description, any extra
prompted variables, post-generate hints) — see
[`crates/scaffold`](../crates/scaffold) for the format. It is metadata only
and is never copied into the generated project.
