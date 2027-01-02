use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

#[account(discriminator = [0, 1])]
pub struct Old {
    pub value: u64,
}

#[account(discriminator = 2)]
pub struct New {
    pub value: u64,
}

impl From<Old> for New {
    fn from(old: Old) -> Self {
        Self { value: old.value }
    }
}

#[derive(Accounts)]
pub struct Upgrade {
    #[account(mut)]
    pub payer: Signer,
    #[account(migrate(from = Old, payer = payer))]
    pub acct: Account<New>,
    pub system_program: Program<SystemProgram>,
}

#[program]
mod migrating {
    use super::*;

    #[instruction(0)]
    pub fn upgrade(_ctx: Ctx<Upgrade>) -> Result<()> {
        Ok(())
    }
}

fn main() {}
