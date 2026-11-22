// `sqlx::migrate!` embeds the migrations at compile time; without this a
// new migration file alone would not rebuild the crate, and a test or a
// binary would run without it (sqlx's own advice).
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
