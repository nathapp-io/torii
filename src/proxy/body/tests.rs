use super::*;
use crate::proxy::load::Load;

/// The memory behind it, which may be more than its length.
fn behind(bytes: Bytes) -> usize {
    bytes.try_into_mut().unwrap().capacity()
}

fn chunked(parts: usize, size: usize) -> Body {
    let parts = (0..parts).map(move |_| Ok::<_, std::io::Error>(vec![b'x'; size]));
    Body::from_stream(stream::iter(parts))
}

#[tokio::test]
async fn a_kept_body_has_no_more_memory_than_it_counts() {
    let load = Arc::new(Load::default());
    let wait = Duration::from_secs(5);

    let body = RequestBody::read(chunked(3, 3000), true, wait, load.kept(1 << 20)).await;

    let Ok(RequestBody::Replayable { bytes, kept, .. }) = body else {
        panic!("it was not kept");
    };
    assert_eq!(load.body_bytes(), 9000);
    assert_eq!(behind(bytes), 9000);
    drop(kept);

    // What was read before the budget ran out.
    let body = RequestBody::read(chunked(4, 3000), true, wait, load.kept(9500)).await;

    let Ok(RequestBody::Once { mut read, .. }) = body else {
        panic!("it was kept");
    };
    assert_eq!(read.len(), 2);
    assert_eq!(behind(read.remove(0)), 9000);
}
