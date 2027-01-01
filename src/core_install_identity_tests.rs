use super::super::*;
use super::{family, Lookup, SEAL};
use std::os::unix::fs::DirBuilderExt;

// Retail desktop shape: TitleId and MSAAppId, but no Game/StoreId.
const BASE: &str = "9P803Z6RKF6T";
const OFFER: &str = "AAA000000001";
const CID: &str = "d35ecc48-cf07-4313-8316-4d4e06343dd6";
const FAMILY: &str = "RatalaikaGames.ScurgeHive_evtzxnwt5e7ra";
const ACCOUNT: &str = "store@example.invalid";
const EXE: &str = "ScurgeHive.exe";
const CONFIG: &str = r#"<Game configVersion="1">
  <Identity Name="RatalaikaGames.ScurgeHive" Publisher="CN=BE97F66C-68CF-4441-8479-2CF4C0C28DB3" Version="1.0.3.0"/>
  <ExecutableList><Executable Name="ScurgeHive.exe" Id="Game" TargetDeviceFamily="PC"/></ExecutableList>
  <MSAAppId>000000004158901F</MSAAppId><TitleId>7B404BDB</TitleId>
</Game>"#;
const APPX: &str = r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="RatalaikaGames.ScurgeHive" Publisher="CN=BE97F66C-68CF-4441-8479-2CF4C0C28DB3" Version="1.0.3.0" ProcessorArchitecture="x64"/>
  <Dependencies><TargetDeviceFamily Name="Windows.Desktop"/></Dependencies>
  <Applications><Application Id="Game" Executable="ScurgeHive.exe" EntryPoint="Windows.FullTrustApplication"/></Applications>
</Package>"#;
const DONE: &[u8] = br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#;
const RESUME: &[u8] = br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":0,"totalBytes":0}"#;

fn catalog(market: &str, base: &str, cid: &str) -> io::Result<String> {
    assert_eq!((market, base, cid), ("US", BASE, CID));
    Ok(FAMILY.into())
}
fn no_lookup(_: &str, _: &str, _: &str) -> io::Result<String> {
    panic!("a present or invalid Store ID must not trigger catalog recovery")
}

#[test]
fn missing_store_id_fresh_and_prepared_resume_reload_and_launch() {
    assert_eq!(
        family(
            "Microsoft.WindowsCalculator",
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
        ),
        "Microsoft.WindowsCalculator_8wekyb3d8bbwe"
    );
    for resume in [false, true] {
        let slot = tempfile::Builder::new().prefix("catalog-base-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let lease = File::open(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let library = crate::core_game_libraries::selected(&profile, &lease, owner, "default", true).unwrap();
        let path = library.path.join("Fixture-Game");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let stage = File::open(&path).unwrap();
        let id = "AAA000000001-1234567890abcdef1234567890abcdef";
        let receipt = Receipt::begin_named(
            &lease,
            owner,
            id,
            OFFER,
            BASE,
            CID,
            "US",
            "Fixture",
            &library,
            "Fixture-Game",
            &stage,
            ACCOUNT,
            &[],
        )
        .unwrap()
        .with_fresh_evidence();
        fs::write(path.join("MicrosoftGame.config"), CONFIG).unwrap();
        fs::write(path.join("appxmanifest.xml"), APPX).unwrap();
        fs::write(path.join(".xodus-streaming.msixvc"), b"fixture").unwrap();
        let bytes = [42; 8192];
        fs::write(path.join(EXE), bytes).unwrap();
        let checkpoint = json!({"schema":1,"file":EXE,"checkpoint":{"offset":6656,
            "tailSha256":format!("{:x}", Sha256::digest(&bytes[..6656]))}});
        fs::write(path.join(CHECKPOINT_NAME), checkpoint.to_string()).unwrap();
        assert!(verified_game(&stage, BASE, owner).is_err(), "no proof outside managed completion");
        if resume {
            let before = fs::read(record_path(&lease, id)).unwrap();
            assert!(receipt.finish_with_catalog(DONE, |_, _, _| Err(invalid("Store unavailable"))).is_err());
            assert_eq!(fs::read(record_path(&lease, id)).unwrap(), before);
            assert_eq!(recovery_selection(&profile, id).unwrap()["selectedContentId"], CID);
            let receipt = Receipt::recover(&lease, owner, id, OFFER, BASE, CID, "US")
                .unwrap()
                .bind_resumed_account(ACCOUNT)
                .unwrap();
            assert_eq!(receipt.finish_with_catalog(RESUME, catalog).unwrap(), 0);
        } else {
            assert_eq!(receipt.finish_with_catalog(DONE, catalog).unwrap(), 10);
        }
        let lease = File::open(&profile).unwrap();
        let record = read_json(&lease, &format!("rust-install-{id}.json"), owner).unwrap();
        assert_eq!(record["state"], "complete");
        assert_eq!(record[SEAL].as_str().unwrap().len(), 64);
        let (games, downloads) = projection(&profile, &lease, owner).unwrap();
        assert_eq!(downloads[0]["status"], "completed");
        let game = &games[0];
        assert_eq!(game["storeId"], BASE);
        assert_eq!(game["licenseAccount"], ACCOUNT);
        assert_eq!(game["installState"], "ready");
        assert_eq!(game["executable"], EXE);
        assert_eq!(game["installedVersion"], "1.0.3.0");
        assert_eq!(crate::core_play::game_path(&profile, game).unwrap(), (id, path.clone()));
        assert!(content_plan(&profile, &lease, owner, id, true).is_ok());
        assert_eq!(fs::read_to_string(path.join("MicrosoftGame.config")).unwrap(), CONFIG);
        assert_eq!(fs::read_to_string(path.join("appxmanifest.xml")).unwrap(), APPX);
        let rejected = || {
            assert!(project_selected(&profile, &lease, owner, Some(id)).unwrap().0.is_empty());
            assert!(content_plan(&profile, &lease, owner, id, true).is_err());
        };
        for (field, replacement) in [
            ("market", "CZ"),
            ("base", OFFER),
            ("offer", BASE),
            ("licenseAccount", "other@example.invalid"),
            ("content", "12345678-1234-abcd-9876-123456789abc"),
            (SEAL, "wrong"),
        ] {
            let mut changed = record.clone();
            changed[field] = replacement.into();
            save(&lease, id, &changed, false).unwrap();
            rejected();
        }
        let mut unbound = record.clone();
        unbound.as_object_mut().unwrap().remove(SEAL);
        save(&lease, id, &unbound, false).unwrap();
        rejected();
        save(&lease, id, &record, false).unwrap();
        for (file, original, changed) in [
            ("MicrosoftGame.config", CONFIG, CONFIG.replace("</Game>", &format!("<StoreId>{BASE}</StoreId></Game>"))),
            ("MicrosoftGame.config", CONFIG, CONFIG.replace("7B404BDB", "7B404BDA")),
            ("appxmanifest.xml", APPX, APPX.replace("1.0.3.0", "1.0.4.0")),
        ] {
            fs::write(path.join(file), changed).unwrap();
            rejected();
            fs::write(path.join(file), original).unwrap();
        }
        fs::write(path.join(EXE), [43; 8192]).unwrap();
        rejected();
    }
}

#[test]
fn missing_store_id_is_not_a_bypass_for_malformed_packages() {
    let profile = tempfile::tempdir().unwrap();
    let lease = File::open(profile.path()).unwrap();
    let owner = lease.metadata().unwrap().uid();
    let library = crate::core_game_libraries::selected(profile.path(), &lease, owner, "default", true).unwrap();
    let path = library.path.join("fixture");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let stage = File::open(&path).unwrap();
    let test = |id: &str, config: &str, appx: &str, exe: &[u8], lookup: Lookup| {
        let receipt = Receipt::begin_named(
            &lease,
            owner,
            id,
            OFFER,
            BASE,
            CID,
            "US",
            "Fixture",
            &library,
            "fixture",
            &stage,
            ACCOUNT,
            &[],
        )
        .unwrap();
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        fs::write(path.join("appxmanifest.xml"), appx).unwrap();
        fs::write(path.join(EXE), exe).unwrap();
        let result = receipt.finish_with_catalog(DONE, lookup);
        let row = read_json(&lease, &format!("rust-install-{id}.json"), owner).unwrap();
        assert_eq!(row["state"], if result.is_ok() { "complete" } else { "prepared" });
        assert!(row.get(SEAL).is_none());
        result
    };
    for (id, field) in [
        ("empty", "<StoreId/>"),
        ("wrong", "<StoreId>AAA000000001</StoreId>"),
        ("attribute", "<Other StoreId=\"AAA000000001\"/>"),
        ("mixed", "<StoreId>9P803Z6RKF6T</StoreId><StoreId>AAA000000001</StoreId>"),
        ("duplicate", "<StoreId>9P803Z6RKF6T</StoreId><StoreId>9P803Z6RKF6T</StoreId>"),
        ("nested", "<Other><StoreId>9P803Z6RKF6T</StoreId></Other>"),
    ] {
        assert!(test(id, &CONFIG.replace("</Game>", &format!("{field}</Game>")), APPX, b"MZ", no_lookup).is_err());
    }
    assert!(test("other", CONFIG, APPX, b"MZ", |_, _, _| Ok("RatalaikaGames.ScurgeHive_other".into())).is_err());
    for (id, from, to) in [
        ("publisher", "CN=BE97", "CN=DEAD"),
        ("name", "RatalaikaGames", "Other"),
        ("version", "1.0.3.0", "1.1.3.0"),
        ("application", "Id=\"Game\"", "Id=\"Foo\""),
        ("exe", EXE, "Other.exe"),
        ("platform", "Windows.Desktop", "Windows.Xbox"),
    ] {
        assert!(test(id, CONFIG, &APPX.replace(from, to), b"MZ", no_lookup).is_err());
    }
    assert!(test("both", &CONFIG.replace("CN=BE97", "CN=DEAD"), &APPX.replace("CN=BE97", "CN=DEAD"), b"MZ", catalog)
        .is_err());
    assert!(test("badexe", CONFIG, APPX, b"bad", catalog).is_err());
    let normal = CONFIG.replace("</Game>", &format!("<StoreId>{BASE}</StoreId></Game>"));
    assert!(test("normal", &normal, "<Package/>", b"MZ", no_lookup).is_ok());
}
