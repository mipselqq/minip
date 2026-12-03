#[tokio::main(flavor = "current_thread")]
async fn main() {
    let status = minip_backend::tun::helper_exit_code().await;
    if status != 0 {
        std::process::exit(status);
    }
}
