#[tokio::main(flavor = "current_thread")]
async fn main() {
    if minip_backend::tun::helper().await.is_err() {
        std::process::exit(1);
    }
}
