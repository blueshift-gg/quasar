use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

#[account(discriminator = 1)]
pub struct Profile {
    #[max_len(16)]
    pub name: String,
}

#[derive(Accounts)]
pub struct Claim {
    #[account(zero)]
    pub profile: Account<Profile>,
}

fn main() {}
