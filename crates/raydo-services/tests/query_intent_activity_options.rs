use std::sync::{Arc, Mutex};

use raydo_services::ams::{DeclaredComponent, Filter, IntentFacts};
use raydo_services::host::Wiring;
use raydo_services::pms::{
    ActivityDeclaration, ActivityInfo, PmsService, PmsState, GET_RESOLVED_FILTER,
};
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceObject;

const PKG: &str = "dev.acos.fixtures.helloviews";
const DEFAULT_CATEGORY: &str = "android.intent.category.DEFAULT";

fn add_activity(state: &mut PmsState, class: &str, actions: &[&str]) {
    let name = format!("{PKG}.{class}");
    state.primary_mut().package.activities.push(ActivityInfo {
        name: name.clone(),
        package_name: PKG.into(),
        launch_mode: 0,
        document_launch_mode: 0,
        max_recents: 0,
        flags: 0,
        theme: 0,
        label_res: 0,
        non_localized_label: None,
        exported: true,
        parent_activity_name: String::new(),
        meta_data: Vec::new(),
        declared: ActivityDeclaration::default(),
    });
    state.primary_mut().manifest.activities.push(DeclaredComponent {
        package: PKG.into(),
        class: name,
        exported: true,
        permission: None,
        launch_mode: 0,
        filters: vec![Filter {
            actions: actions.iter().map(|a| (*a).to_string()).collect(),
            categories: vec![DEFAULT_CATEGORY.into()],
            ..Filter::default()
        }],
    });
}

fn test_state() -> PmsState {
    let mut state = PmsState::new();
    state.primary_mut().package.activities.clear();
    state.primary_mut().manifest.activities.clear();
    add_activity(&mut state, "ViewA", &["com.example.VIEW"]);
    add_activity(&mut state, "ViewB", &["com.example.VIEW"]);
    add_activity(&mut state, "EditC", &["com.example.EDIT"]);
    state
}

fn component_name(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.into())),
            Value::Str(Some(class.into())),
        ],
    )
}

fn query(
    service: &mut PmsService,
    caller: Option<(&str, &str)>,
    specifics: Option<Vec<IntentFacts>>,
    intent: &IntentFacts,
    flags: i64,
) -> Vec<Parcelable> {
    let caller = caller.map_or(Parcelable::Null, |(package, class)| {
        component_name(package, class)
    });
    let specific_types = specifics.as_ref().map(|items| {
        Value::StringArray(Some(
            (0..items.len()).map(|_| None).collect::<Vec<_>>(),
        ))
    });
    let specifics = specifics.map_or(Value::List(None), |items| {
        Value::List(Some(
            items
                .into_iter()
                .map(|intent| Value::Parcelable(intent.to_parcelable()))
                .collect(),
        ))
    });
    let method = raydo_aidl::lookup_by_name(
        "android.content.pm.IPackageManager",
        "queryIntentActivityOptions",
    )
    .expect("method");
    let args = [
        Value::TypedObject(caller),
        specifics,
        specific_types.unwrap_or(Value::StringArray(None)),
        Value::TypedObject(intent.to_parcelable()),
        Value::Str(None),
        Value::Long(flags),
        Value::Int(0),
    ];
    let reply = service
        .call("android.content.pm.IPackageManager", method, &args)
        .expect("queryIntentActivityOptions");
    let Value::TypedObject(slice) = &reply.reply[0] else {
        panic!("ParceledListSlice expected");
    };
    raydo_services::parcelable::parceled_list_items(slice)
        .expect("slice")
        .iter()
        .map(|item| {
            item.as_parcelable()
                .expect("ResolveInfo")
                .clone()
        })
        .collect()
}

fn activity_name(resolve_info: &Parcelable) -> String {
    let Some(Value::Cond {
        present: true,
        values,
    }) = resolve_info.field(0)
    else {
        panic!("missing component");
    };
    let Some(Value::Parcelable(component)) = values.first() else {
        panic!("missing component payload");
    };
    component
        .field(0)
        .and_then(Value::as_str)
        .expect("activity class")
        .to_string()
}

fn specific_index(resolve_info: &Parcelable) -> i32 {
    resolve_info
        .field(5)
        .and_then(Value::as_int)
        .expect("specificIndex")
}

#[test]
fn query_intent_activity_options_orders_specifics_and_removes_duplicates() {
    let state = Arc::new(Mutex::new(test_state()));
    let mut service = PmsService::new(Arc::clone(&state), Wiring::default());
    let view = IntentFacts::action("com.example.VIEW");

    let generic = query(&mut service, None, None, &view, 0);
    let names: Vec<String> = generic.iter().map(|ri| activity_name(ri)).collect();
    assert_eq!(
        names,
        [format!("{PKG}.ViewA"), format!("{PKG}.ViewB")]
    );

    let explicit = IntentFacts::explicit(PKG, format!("{PKG}.ViewB"));
    let with_specific = query(&mut service, None, Some(vec![explicit]), &view, 0);
    let names: Vec<String> = with_specific.iter().map(|ri| activity_name(ri)).collect();
    assert_eq!(names, [format!("{PKG}.ViewB"), format!("{PKG}.ViewA")]);
    assert_eq!(specific_index(&with_specific[0]), 0);
    assert_eq!(specific_index(&with_specific[1]), -1);

    let edit = IntentFacts::action("com.example.EDIT");
    let with_implicit = query(&mut service, None, Some(vec![edit]), &view, 0);
    let names: Vec<String> = with_implicit.iter().map(|ri| activity_name(ri)).collect();
    assert_eq!(
        names,
        [
            format!("{PKG}.EditC"),
            format!("{PKG}.ViewA"),
            format!("{PKG}.ViewB")
        ]
    );
    assert_eq!(specific_index(&with_implicit[0]), 0);

    let without_caller = query(
        &mut service,
        Some((PKG, &format!("{PKG}.ViewA"))),
        None,
        &view,
        0,
    );
    let names: Vec<String> = without_caller.iter().map(|ri| activity_name(ri)).collect();
    assert_eq!(names, [format!("{PKG}.ViewB")]);

    let filtered = query(
        &mut service,
        None,
        None,
        &view,
        GET_RESOLVED_FILTER,
    );
    let Some(Value::Cond {
        present: true,
        values,
    }) = filtered[0].field(1)
    else {
        panic!("filter missing");
    };
    let Some(Value::Parcelable(filter)) = values.first() else {
        panic!("filter payload missing");
    };
    assert_eq!(
        filter.field(0),
        Some(&Value::StringArray(Some(vec![Some("com.example.VIEW".into())])))
    );
    let unfiltered = query(&mut service, None, None, &view, 0);
    assert!(matches!(
        unfiltered[0].field(1),
        Some(Value::Cond { present: false, .. })
    ));
}
