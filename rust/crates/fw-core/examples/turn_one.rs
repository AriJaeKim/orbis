//! Offline benchmark for paired first-turn measurements. Pipe a JSON array
//! of MatchedTurn rows into cargo run -p fw-core --example turn_one.
//! Verify injections are off and task, model and harness match before pairing.
//! Null indicates an incomplete observation or nonpositive baseline delta.
use fw_core::turn_meter::turn_one::{self, MatchedTurn};
use std::io::{self, Read};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const MAX_INPUT_BYTES: u64 = 8 * 1024 * 1024;
    let mut data = Vec::new();
    io::stdin().lock().take(MAX_INPUT_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_INPUT_BYTES {
        return Err("benchmark input exceeds 8 MiB".into());
    }
    let rows: Vec<MatchedTurn> = serde_json::from_slice(&data)?;
    println!("{}", serde_json::to_string(&turn_one::reduction(&rows))?);
    Ok(())
}
