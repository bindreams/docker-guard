use super::*;

/// The proxy encodes characters that the client may send as they are, so its target can be longer than the client's.
#[skuld::test]
async fn a_target_too_long_to_send_is_an_error() {
    let request = DockerRequest {
        method: Method::GET,
        target: format!("/containers/{}/json", "%7B".repeat(30_000)),
        body: None,
    };
    match SocketDocker::new("/no/docker.sock").send(request).await {
        Err(DockerError::Target(_)) => {}
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("answered"),
    }
}
