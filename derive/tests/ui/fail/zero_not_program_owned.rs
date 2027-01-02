use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

const OTHER: Address = Address::new_from_array([9; 32]);

#[account(discriminator = 1, owner = OTHER)]
pub struct External {
    pub value: u64,
}

#[derive(Accounts)]
pub struct Claim {
    #[account(zero)]
    pub ext: Account<External>,
}

#[program]
mod claiming {
    use super::*;

    #[instruction(0)]
    pub fn claim(_ctx: Ctx<Claim>) -> Result {
        Ok(())
    }
}

fn main() {}
