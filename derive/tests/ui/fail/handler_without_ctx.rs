use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

#[program]
mod greeting {
    use super::*;

    #[instruction(0)]
    pub fn greet(amount: u64) -> Result {
        let _ = amount;
        Ok(())
    }
}

fn main() {}
