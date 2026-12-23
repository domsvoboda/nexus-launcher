use super::*;
use std::sync::atomic::{AtomicUsize,Ordering};
use std::time::{Duration, Instant};

fn fixture()->(Value,Vec<ApprovedRelease>) {
    let target=|family|ApprovedRelease{family,allow_prerelease:false,root:"/fixture/runtimes".into(),
        candidate_sha256:"a".repeat(64),tag:"runtime-fixture".into(),prerelease:false,
        active_pointer:Some("b".repeat(64)),exact_channel:Some(false)};
    let plan=json!({"id":"reviewed-plan","nativeApplySupported":true,"items":[
        {"id":"backend","state":"deferred","reason":"Pinned native SDK"},
        {"id":"runtime-nexus","state":"ready","label":"Standard runtime"},
        {"id":"runtime-nexus-cachyos","state":"ready","label":"CachyOS runtime"},
        {"id":"launcher","state":"deferred","reason":"No native channel"}
    ]});
    (plan,vec![target("nexus"),target("nexus-cachyos")])
}
fn finish(batch:&mut State)->Value {
    let limit=Instant::now()+Duration::from_secs(5);
    loop {
        if let Some((_,report))=batch.poll() {return report.unwrap();}
        assert!(Instant::now()<limit);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn success()->Attempt {Attempt{result:Ok(()),committed:true,confirmed:true,build:None,reconciling:false,old_runtime_cleanup:None}}

#[test]
fn component_batch_owns_one_plan_and_retries_only_the_failed_item() {
    let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
    let id=json!("reviewed-plan");let standard=json!("runtime-nexus");
    assert!(batch.start_with("foreign",&plan,&[json!("old-plan")],false,|_,_,_|unreachable!()).is_err());
    assert!(batch.start_with("early",&plan,&[id.clone(),standard.clone()],true,|_,_,_|unreachable!()).is_err());
    batch.start_with("first",&plan,&[id.clone()],false, |target,old,_|{
        assert!(old.is_none());
        if target.family()=="nexus" {
            Attempt{result:Err(invalid("Inert transfer failure")),committed:false,confirmed:false,build:None,reconciling:false,old_runtime_cleanup:None}
        } else { assert_eq!(target.family(),"nexus-cachyos"); success() }
    }).unwrap();
    assert!(batch.start_with("busy",&plan,&[id.clone()],false,|_,_,_|unreachable!()).is_err());
    let report=finish(&mut batch);
    assert_eq!(report["planId"],id);assert_eq!(report["restartRequired"],false);
    assert_eq!(report["items"][0]["outcome"],"deferred");
    assert_eq!(report["items"][1]["outcome"],"failed-before-commit");assert_eq!(report["items"][1]["retryable"],true);
    assert_eq!(report["items"][2]["outcome"],"updated");assert_eq!(report["items"][3]["outcome"],"deferred");
    assert!(batch.start_with("replay",&plan,&[id.clone()],false,|_,_,_|unreachable!()).is_err());
    assert!(batch.start_with("unrelated",&plan,&[id.clone(),json!("runtime-nexus-cachyos")],true,|_,_,_|unreachable!()).is_err());
    batch.start_with("retry",&plan,&[id.clone(),standard],true,|target,old,_|{
        assert_eq!(target.family(),"nexus");assert!(old.is_none());success()
    }).unwrap();
    let retried=finish(&mut batch);assert_eq!(retried["items"][1]["outcome"],"updated");
    for i in [0,2,3] {assert_eq!(report["items"][i],retried["items"][i]);}
    eprintln!("[component-batch] one-plan=true first-failure-stops=false unique-retry=true other-results-unchanged=true no-restart=true");
}

#[test]
fn component_batch_preserves_order_and_never_reinstalls_after_commit() {
    let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
    let id=json!("reviewed-plan");let family=json!("runtime-nexus-cachyos");let mut calls=0;
    batch.start_with("run",&plan,&[id.clone()],false,move |target,old,_|{
        assert!(old.is_none());calls+=1;
        if calls==1 {assert_eq!(target.family(),"nexus");return success();}
        assert_eq!(calls,2);assert_eq!(target.family(),"nexus-cachyos");
        Attempt{result:Err(invalid("Activation verification interrupted")),committed:true,confirmed:true,build:Some("exact-build".into()),reconciling:false,old_runtime_cleanup:None}
    }).unwrap();
    let report=finish(&mut batch);
    assert_eq!(report["items"][1]["outcome"],"updated");
    assert_eq!(report["items"][2]["outcome"],"committed-needs-attention");assert_eq!(report["items"][2]["retryable"],true);
    batch.start_with("verify",&plan,&[id,family],true,|target,old,_|{
        assert_eq!(target.family(),"nexus-cachyos");assert_eq!(old,Some("exact-build"));success()
    }).unwrap();
    assert_eq!(finish(&mut batch)["items"][2]["outcome"],"updated");
}

#[test]
fn component_batch_stale_and_unconfirmed_publication_do_not_allow_retry() {
    for committed in [false,true] {
        let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
        let id=json!("reviewed-plan");
        batch.start_with("run",&plan,&[id.clone()],false,move |target,_,_|{
            if target.family()!="nexus" { assert_eq!(target.family(),"nexus-cachyos"); return success(); }
            let result=Err(if committed {invalid("Unconfirmed publication")} else {stale("The installed build changed")});
            Attempt{result,committed,confirmed:false,build:Some("build".into()),reconciling:false,old_runtime_cleanup:None}
        }).unwrap();
        let report=finish(&mut batch);
        assert_eq!(report["items"][1]["outcome"],if committed {"committed-needs-attention"}else{"stale"});
        assert_eq!(report["items"][1]["retryable"],false);
        assert!(batch.start_with("unsafe",&plan,&[id,json!("runtime-nexus")],true,|_,_,_|unreachable!()).is_err());
    }
}

#[test]
fn committed_or_stale_failure_stops_later_components_but_pre_commit_failure_does_not() {
    let (plan,targets)=fixture();
    let id=json!("reviewed-plan");
    let mut batch=State::default();batch.reset(targets.clone());
    batch.start_with("run",&plan,&[id.clone()],false,|target,_,_|{
        if target.family()=="nexus" {
            Attempt{result:Err(invalid("Inert pre-commit failure")),committed:false,confirmed:false,build:None,reconciling:false,old_runtime_cleanup:None}
        } else { success() }
    }).unwrap();
    let report=finish(&mut batch);
    assert_eq!(report["items"][1]["outcome"],"failed-before-commit");
    assert_eq!(report["items"][2]["outcome"],"updated");

    for (committed, stale_kind) in [(true,false),(false,true)] {
        let mut batch=State::default();batch.reset(targets.clone());
        batch.start_with("run",&plan,&[id.clone()],false,move |target,_,_|{
            assert_eq!(target.family(),"nexus");
            let error=if stale_kind {stale("The installed build changed")} else {invalid("Unconfirmed publication")};
            Attempt{result:Err(error),committed,confirmed:false,build:Some("build".into()),reconciling:false,old_runtime_cleanup:None}
        }).unwrap();
        let report=finish(&mut batch);
        assert_eq!(report["items"][1]["outcome"],if committed {"committed-needs-attention"}else{"stale"});
        assert_eq!(report["items"][2]["outcome"],"not-run");
    }
}

#[test]
fn update_all_applies_reviewed_backend_and_runtimes_before_offering_restart() {
    let (mut plan,targets)=fixture();
    plan["backendReview"]=json!({"version":"0.2.18","sdk":"0.2.15","token":"b".repeat(64)});
    plan["items"][0]["state"]="ready".into();
    plan["launcherReview"]=json!({"version":"0.5.2","url":"fixture","size":4096,"sha256":"c".repeat(64)});
    plan["items"][3]["state"]="ready".into();
    let order=Arc::new(Mutex::new(Vec::new()));
    let fallback=order.clone();let backend_order=order.clone();let launcher_order=order.clone();
    let mut batch=State::default();batch.reset(targets);
    batch.start_with_backend("verified",&plan,&[json!("reviewed-plan")],false,
        move|target,_,_,_|{fallback.lock().unwrap().push(target.family().to_owned());let mut result=success();
            if target.family()=="nexus"{result.old_runtime_cleanup=Some("referenced");}result},
        move|target,_,_|{assert_eq!(target.version,"0.2.18");backend_order.lock().unwrap().push("backend".into());success()},move|target,_,_|{assert_eq!(target.version,"0.5.2");launcher_order.lock().unwrap().push("launcher".into());Ok(())}).unwrap();
    let report=finish(&mut batch);
    assert_eq!(*order.lock().unwrap(),["backend","nexus","nexus-cachyos","launcher"]);
    assert_eq!(report["restartRequired"],true);
    assert_eq!(report["items"][1]["outcome"],"updated");
    assert_eq!(report["items"][1]["oldRuntimeCleanup"],"referenced");
    assert_eq!(report["items"][2]["outcome"],"updated");
    assert!(report["items"][2].get("oldRuntimeCleanup").is_none());
    assert_eq!(report["items"][3]["outcome"],"updated");
}

#[test]
fn component_batch_progress_reports_finished_rows_in_plan_order_while_second_installer_is_held() {
    let (mut plan,targets)=fixture();
    plan["items"].as_array_mut().unwrap().insert(1,json!({"id":"runtime-nexus-optional","state":"skipped","reason":"This optional managed family is not installed."}));
    let (started_tx,started_rx)=std::sync::mpsc::channel::<()>();
    let (release_tx,release_rx)=std::sync::mpsc::channel::<()>();
    let calls=Arc::new(AtomicUsize::new(0));
    let installer_calls=calls.clone();
    let mut batch=State::default();batch.reset(targets);
    let id=json!("reviewed-plan");
    batch.start_with("run",&plan,&[id.clone()],false,move |target,old,_|{
        assert!(old.is_none());
        let call=installer_calls.fetch_add(1,Ordering::SeqCst)+1;
        match call {
            1=>{assert_eq!(target.family(),"nexus");success()}
            2=>{assert_eq!(target.family(),"nexus-cachyos");started_tx.send(()).unwrap();release_rx.recv_timeout(Duration::from_secs(5)).unwrap();success()}
            _=>panic!("an optional skipped component reached an installer"),
        }
    }).unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst),2);
    let mut view=json!({"plan":plan.clone()});
    batch.project(&mut view);
    let progress=view["progress"].as_object().expect("running batch exposes progress");
    let mut keys=progress.keys().map(String::as_str).collect::<Vec<_>>();keys.sort();
    assert_eq!(keys,["activeId","items","planId","requestId"]);
    assert_eq!(view["progress"]["requestId"],"run");
    assert_eq!(view["progress"]["planId"],id);
    assert_eq!(view["progress"]["activeId"],"runtime-nexus-cachyos");
    assert_eq!(view["phase"],"CachyOS runtime");
    let items=view["progress"]["items"].as_array().unwrap();
    assert_eq!(items.len(),3);
    let mut row_keys=items[0].as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();row_keys.sort();
    assert_eq!(row_keys,["committed","id","message","outcome","retryable"]);
    assert_eq!(items[0]["id"],"backend");assert_eq!(items[0]["outcome"],"deferred");
    assert_eq!(items[1]["id"],"runtime-nexus-optional");assert_eq!(items[1]["outcome"],"skipped");
    assert_eq!(items[1]["committed"],false);assert_eq!(items[1]["retryable"],false);
    assert_eq!(items[1]["message"],"This optional managed family is not installed.");
    assert_eq!(items[2]["id"],"runtime-nexus");assert_eq!(items[2]["outcome"],"updated");
    assert_eq!(items[2]["committed"],true);assert_eq!(items[2]["retryable"],false);
    assert!(items[2]["message"].is_null());
    assert!(items.iter().all(|row|row["id"]!="runtime-nexus-cachyos"&&row["id"]!="launcher"));
    assert!(items.iter().all(|row|plan["items"].as_array().unwrap().iter().any(|item|item["id"]==row["id"])));
    let held=items.to_vec();
    assert!(view.get("result").is_none());
    let mut other=State::default();
    let mut other_view=json!({});
    other.project(&mut other_view);
    assert!(other_view.get("progress").is_none());
    release_tx.send(()).unwrap();
    let report=finish(&mut batch);
    for (index,row) in held.iter().enumerate() {assert_eq!(row,&report["items"][index]);}
    assert_eq!(report["items"][3]["outcome"],"updated");
    assert_eq!(report["items"][4]["outcome"],"deferred");
    assert_eq!(calls.load(Ordering::SeqCst),2);
    let mut done=json!({"plan":plan});
    batch.project(&mut done);
    assert_eq!(done["result"],report);
    assert!(done.get("progress").is_none());
}

#[test]
fn component_batch_retry_progress_keeps_verified_rows_but_withholds_the_retried_row() {
    let (plan,targets)=fixture();
    let id=json!("reviewed-plan");
    let mut batch=State::default();batch.reset(targets);
    batch.start_with("first",&plan,&[id.clone()],false,|target,_,_|{
        if target.family()=="nexus" {
            Attempt{result:Err(invalid("Inert transfer failure")),committed:false,confirmed:false,build:None,reconciling:false,old_runtime_cleanup:None}
        } else {success()}
    }).unwrap();
    let first=finish(&mut batch);
    assert_eq!(first["items"][1]["outcome"],"failed-before-commit");
    assert_eq!(first["items"][2]["outcome"],"updated");
    let (started_tx,started_rx)=std::sync::mpsc::channel::<()>();
    let (release_tx,release_rx)=std::sync::mpsc::channel::<()>();
    batch.start_with("retry",&plan,&[id.clone(),json!("runtime-nexus")],true,move |target,old,_|{
        assert_eq!(target.family(),"nexus");
        assert!(old.is_none());
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        success()
    }).unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut view=json!({"plan":plan.clone()});
    batch.project(&mut view);
    assert_eq!(view["progress"]["requestId"],"retry");
    assert_eq!(view["progress"]["planId"],id);
    assert_eq!(view["progress"]["activeId"],"runtime-nexus");
    let items=view["progress"]["items"].as_array().unwrap();
    assert_eq!(items.len(),3);
    assert!(items.iter().all(|row|row["id"]!="runtime-nexus"));
    assert_eq!(items[0],first["items"][0]);
    assert_eq!(items[1],first["items"][2]);
    assert_eq!(items[2],first["items"][3]);
    assert_eq!(view["result"],first);
    release_tx.send(()).unwrap();
    let retried=finish(&mut batch);
    assert_eq!(retried["items"][1]["outcome"],"updated");
    for index in [0,2,3] {assert_eq!(retried["items"][index],first["items"][index]);}
}

#[test]
fn component_batch_progress_without_an_active_installer_uses_null_and_reports_no_fake_fields() {
    let (plan,_)=fixture();
    let progress=Progress::new("reviewed-plan",plan["items"].as_array().unwrap(),&[],None);
    let view=progress.view("apply-request");
    let mut keys=view.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>();keys.sort();
    assert_eq!(keys,["activeId","items","planId","requestId"]);
    assert_eq!(view["requestId"],"apply-request");
    assert_eq!(view["planId"],"reviewed-plan");
    assert!(view["activeId"].is_null());
    assert!(view["items"].as_array().unwrap().is_empty());
    assert!(view.get("percentage").is_none()&&view.get("bytes").is_none());
}

#[test]
fn component_batch_exposes_asset_transfer_only_until_verification() {
    let (plan,targets)=fixture();
    let (stage_tx,stage_rx)=std::sync::mpsc::channel::<()>();
    let (go_tx,go_rx)=std::sync::mpsc::channel::<()>();
    let timeout=Duration::from_secs(5);
    let mut batch=State::default();batch.reset(targets);
    batch.start_with_backend("run",&plan,&[json!("reviewed-plan")],false,move |target,_,_,meter|{
        if target.family()=="nexus" {
            let mut reader=Meter::reader(Some(meter),b"payload!".as_slice(),Some(8));
            let mut bytes=[0;4];
            reader.read_exact(&mut bytes).unwrap();
            stage_tx.send(()).unwrap();go_rx.recv_timeout(timeout).unwrap();
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(reader.read(&mut bytes).unwrap(),0);
            stage_tx.send(()).unwrap();go_rx.recv_timeout(timeout).unwrap();
        }
        success()
    },|_,_,_|unreachable!(),|_,_,_|unreachable!()).unwrap();
    stage_rx.recv_timeout(timeout).unwrap();
    let mut view=json!({});batch.project(&mut view);
    assert_eq!(view["progress"]["transfer"]["componentId"],"runtime-nexus");
    assert_eq!(view["progress"]["transfer"]["receivedBytes"],4);
    assert_eq!(view["progress"]["transfer"]["totalBytes"],8);
    go_tx.send(()).unwrap();stage_rx.recv_timeout(timeout).unwrap();
    let mut view=json!({});batch.project(&mut view);
    assert_eq!(view["progress"]["activeId"],"runtime-nexus");
    assert!(view["progress"].get("transfer").is_none());
    go_tx.send(()).unwrap();
    assert_eq!(finish(&mut batch)["items"][1]["outcome"],"updated");
}
