//! The `imgen` binary. All behavior lives in the library (`imgen::app`).

#[tokio::main]
async fn main() {
    imgen::app::main().await
}
