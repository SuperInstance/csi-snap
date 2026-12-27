//! Prints the fixed state footprint of the pipeline components.
//! Run: `cargo run --example footprint`
use csi_snap::{BudgetLedger, CsiSnapper, Deadband, EventRecord, SnapDetector};

fn main() {
    println!("Deadband      {:>3} B", core::mem::size_of::<Deadband>());
    println!(
        "SnapDetector  {:>3} B",
        core::mem::size_of::<SnapDetector>()
    );
    println!(
        "BudgetLedger  {:>3} B",
        core::mem::size_of::<BudgetLedger>()
    );
    println!("CsiSnapper    {:>3} B", core::mem::size_of::<CsiSnapper>());
    println!("EventRecord   {:>3} B", core::mem::size_of::<EventRecord>());
}
