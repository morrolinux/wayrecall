//! Security keys (FIDO2) that open the archive, each with its PIN.

use anyhow::{ensure, Result};
use clap::Subcommand;

use crate::archive::{Location, Unlock};
use crate::prompt;

#[derive(Subcommand)]
pub enum Action {
    /// Let the key plugged in open the archive. Asks for its PIN and two
    /// touches. The passphrase and the recovery key keep working.
    Add {
        /// To tell it from others, as in "blue" or "spare".
        name: String,
        #[command(flatten)]
        unlock: Unlock,
    },
    /// The keys that open the archive.
    List,
    /// Stop a key from opening the archive. Copies of the account file made
    /// before, as one in a bucket's history, still open with it.
    Remove { name: String },
    /// Security keys plugged in.
    Found,
}

pub fn run(action: &Action, location: &Location) -> Result<()> {
    match action {
        Action::Add { name, unlock } => add(location, name, unlock),
        Action::List => {
            for name in location.open()?.sealed_account()?.keys() {
                println!("{name}");
            }
            Ok(())
        }
        Action::Remove { name } => {
            let store = location.open()?;
            let mut sealed = store.sealed_account()?;
            sealed.remove_key(name)?;
            store.save_sealed_account(&sealed)?;
            println!("\"{name}\" no longer opens the archive; old copies of the account file still open with it");
            Ok(())
        }
        Action::Found => {
            let keys = wayrecall_fido::keys()?;
            ensure!(!keys.is_empty(), "no security key found");
            for key in keys {
                println!("{}  {}", key.path, key.product);
            }
            Ok(())
        }
    }
}

fn add(location: &Location, name: &str, unlock: &Unlock) -> Result<()> {
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let mut sealed = store.sealed_account()?;
    let pin = prompt::secret("PIN of the security key to add: ")?;
    let pin = pin.trim_end_matches(['\r', '\n']);
    let mut touches = 0;
    wayrecall_fido::add(&account, &mut sealed, name, pin, &mut || {
        touches += 1;
        eprintln!("Touch the security key ({touches} of 2).");
    })?;
    store.save_sealed_account(&sealed)?;
    println!(
        "\"{}\" opens the archive, with its PIN: use --key, or the button in the app",
        name.trim()
    );
    Ok(())
}
