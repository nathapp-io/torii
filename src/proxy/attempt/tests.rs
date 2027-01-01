use super::*;

#[derive(Debug, thiserror::Error)]
#[error("{text}")]
struct Layer {
    text: &'static str,
    #[source]
    source: Option<Box<Layer>>,
}

fn layer(text: &'static str, source: Option<Layer>) -> Layer {
    let source = source.map(Box::new);
    Layer { text, source }
}

#[test]
fn the_cause_chain_joins_every_source_and_hides_the_host() {
    let inner = layer("certificate not valid for zz-host.test", None);
    let error = layer("sending failed", Some(layer("connect", Some(inner))));

    let chain = cause_chain(&error, Some("zz-host.test"));

    let expected = "connect: certificate not valid for <host>";
    assert_eq!(chain.as_deref(), Some(expected));
    assert_eq!(cause_chain(&layer("alone", None), None), None);
}
