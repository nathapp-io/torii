//! An error shown with its causes, as `serve` and the reset show one, says
//! nothing twice.

use torii::admin::socket;
use torii::config::Config;
use torii::paths::Home;
use torii::secret::MasterKey;
use torii::store::Store;

fn assert_once(error: impl std::error::Error + Send + Sync + 'static) {
    let alone = error.to_string();

    let with_causes = format!("{:#}", anyhow::Error::new(error));

    assert_eq!(with_causes, alone);
}

#[tokio::test]
async fn no_error_text_is_printed_twice() {
    let tmp = tempfile::TempDir::new().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, "not a database, and long enough to be seen as none").unwrap();
    let below = file.join("below");

    assert_once(Config::load(tmp.path()).err().unwrap());
    assert_once(Home { dir: below.clone() }.ensure().err().unwrap());
    assert_once(socket::bind(&below).map(drop).err().unwrap());
    assert_once(MasterKey::load(&below).err().unwrap());
    assert_once(Store::open(&below).await.err().unwrap());
    assert_once(Store::open(&file).await.err().unwrap());
    let store = Store::open(&tmp.path().join("db")).await.unwrap();
    assert_once(store.copy_to(&file).await.err().unwrap());
}
