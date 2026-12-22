# Vault benchmark

A system-owned vault, written in each framework with the same account checks.
The vault is a system-owned PDA, which anyone can fund at the address of any
bump, so the frameworks that check it prove its bump canonical: each candidate
from 255 down is hashed and curve-checked until one is off the curve. Quasar,
Quasar master and the Pinocchio version, which calls `find_program_address`,
do; anchor-next accepts any bump that gives the address.
Agave 4.5.0-rc.1 through Mollusk 0.17.1-agave-4.5.0-rc.1, every feature enabled; `bench/rivals.sh` pins
the other revisions. Programs use platform-tools v1.57 and SBPFv3 except the
pinned Quasar master multisig, which requires SBPFv0. Compute units include the
System Program call. Every run
uses the same user, whose vault's canonical bump is 253, so a search from 255
tries 3 bumps.

| Implementation | deposit (CU) | withdraw (CU) | binary (bytes) |
|---|---:|---:|---:|
| Quasar, this repository | 2186 | 2224 | 4696 |
| Quasar master (b0de7db) | 2198 | 2219 | 5680 |
| anchor-next v2 (2cdb58b) | 2344 | 2391 | 6720 |
| Pinocchio 0.12.0, by hand | 5758 | 5771 | 4600 |

## A vault the program owns

Quasar master's vault example, unmodified, and the same vault written here
(`examples/lamport-vault`): deposits go through the System Program into a vault
the program owns, and withdrawals take lamports straight out, with no call.

| Implementation | deposit (CU) | withdraw (CU) | binary (bytes) |
|---|---:|---:|---:|
| Quasar, this repository | 2185 | 1032 | 3840 |
| Quasar master (b0de7db) | 2196 | 1035 | 4800 |

## Escrow

Quasar master's escrow example, unmodified, and the same escrow written here
(`examples/escrow`), on classic SPL Token (the pinned ELF in `test/programs`):
make, then take; and make, then refund. Both log the same events; the rewrite
also accepts Token-2022 accounts.
The maker's token account
for mint B and the vault are created by `make`; the taker's account for mint
A by `take`.

| Implementation | make (CU) | take (CU) | refund (CU) | binary (bytes) |
|---|---:|---:|---:|---:|
| Quasar, this repository | 21003 | 22878 | 10598 | 28304 |
| the same, built with `debug` | 22057 | 23992 | 11174 | 90952 |
| Quasar master (b0de7db) | 21002 | 22872 | 10574 | 41584 |

## Multisig

Quasar master's multisig example, unmodified, and the same multisig written
here (`examples/multisig`): three members, a threshold of two. The rewrite
sizes the configuration to its content.

| Implementation | create (CU) | deposit (CU) | execute (CU) | binary (bytes) |
|---|---:|---:|---:|---:|
| Quasar, this repository | 2023 | 1958 | 2372 | 23672 |
| Quasar master (b0de7db) | 3347 | 1948 | 2436 | 26440 |

## AMM

`examples/amm`, a constant-product pool on the same classic SPL Token ELF;
no other framework here has one. Initialize creates the pool, its two vaults and its
LP mint; the deposit is the first.

| Implementation | initialize (CU) | deposit (CU) | swap (CU) | withdraw (CU) | binary (bytes) |
|---|---:|---:|---:|---:|---:|
| Quasar, this repository | 20016 | 17720 | 12066 | 17914 | 42240 |
| the same, built with `debug` | 21224 | 19004 | 12953 | 19145 | 112000 |

## On p-token

The escrow above with p-token, built from a pinned revision by
`bench/rivals.sh`, as the Token program. Initializing the accounts an
instruction creates in one call (p-token's `Batch`) was measured at 620
compute units less for `make` and declined: Token-2022 has no `Batch`, nor
do associated token accounts go through it.

| Implementation | make (CU) | take (CU) | refund (CU) | binary (bytes) |
|---|---:|---:|---:|---:|
| Quasar, this repository | 8558 | 6913 | 3139 | 28304 |
| Quasar master (b0de7db) | 8557 | 6907 | 3115 | 41584 |

What each instruction's compute units go to: the programs it calls, the
calls themselves at 946 each, the System Program at 150 an
instruction, and what is left: the program's own code and its syscalls.

| Instruction | total | called programs | calls | calls (CU) | System | left |
|---|---:|---:|---:|---:|---:|---:|
| Quasar, this repository, make | 8558 | 576 | 6 | 5676 | 450 | 1856 |
| Quasar, this repository, take | 6913 | 528 | 5 | 4730 | 150 | 1505 |
| Quasar, this repository, refund | 3139 | 201 | 2 | 1892 | 0 | 1046 |
| Quasar master (b0de7db), make | 8557 | 576 | 6 | 5676 | 450 | 1855 |
| Quasar master (b0de7db), take | 6907 | 528 | 5 | 4730 | 150 | 1499 |
| Quasar master (b0de7db), refund | 3115 | 201 | 2 | 1892 | 0 | 1022 |
