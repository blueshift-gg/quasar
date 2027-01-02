use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

#[account(discriminator = 1)]
pub struct StateV1 {
    pub value: u64,
}

#[account(discriminator = 2)]
pub struct StateV2 {
    pub value: u64,
}

impl From<StateV1> for StateV2 {
    fn from(old: StateV1) -> Self {
        Self { value: old.value }
    }
}

#[derive(Accounts)]
pub struct Claim {
    #[account(mut)]
    pub payer: Signer,
    #[account(migrate(from = StateV1, payer = payer), zero)]
    pub state: Account<StateV2>,
    pub system_program: Program<SystemProgram>,
}

fn main() {}
