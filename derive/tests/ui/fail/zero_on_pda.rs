use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

#[account(discriminator = 1)]
#[seeds(b"state")]
pub struct State {
    pub value: u64,
}

#[derive(Accounts)]
pub struct Claim {
    #[account(zero)]
    pub state: Pda<Account<State>>,
}

fn main() {}
