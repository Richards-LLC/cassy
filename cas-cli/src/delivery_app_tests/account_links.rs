//! `account_links` through the `cas` application: a retired account folder
//! is recognised by the application's account registry.

use crate::account_links::test_support::{linked_home, logged_out_claude, login};
use crate::account_links::*;
use crate::accounts::Provider;

#[test]
fn recreated_retired_folders_are_named_and_never_linked() {
    let _env = logged_out_claude();
    for provider in Provider::ALL {
        let (home, _) = linked_home(provider);
        let h = home.path();
        let default = h.join(format!(".{}", provider.name()));
        std::fs::create_dir_all(&default).unwrap();
        let ensured = ensure(provider, h, &default).unwrap();
        assert!(ensured.linked.is_empty(), "a retired folder stays unlinked");
        assert_eq!(std::fs::read_dir(&default).unwrap().count(), 0);
        assert_eq!(
            notices(provider, h, &default, &ensured),
            [format!(
                "Warning: ~/.{} is a retired account folder that came back (it has no login); pick a named account: cas accounts list",
                provider.name()
            )]
        );

        // Claude's non-secret email can identify a duplicate. Codex keeps
        // explicit aliases distinct rather than opening auth.json to infer it.
        let typo = h.join(format!("{}a@x.cmo", provider.prefix()));
        login(provider, &typo, "a@x.com");
        let ensured = ensure(provider, h, &typo).unwrap();
        if provider == Provider::Codex {
            assert!(ensured.status.retired.is_none());
            assert_eq!(ensured.linked.len(), provider.shared().len());
            assert_eq!(survey(h).unwrap().iter().filter(|(_, _, s)| s.retired.is_some()).count(), 1);
            continue;
        }
        assert_eq!(
            notices(provider, h, &typo, &ensured),
            [format!(
                "Warning: ~/{p}a@x.cmo is a retired account folder that came back (its login a@x.com duplicates ~/{p}a@x.com); use ~/{p}a@x.com: cas {} a@x.com",
                provider.name(),
                p = provider.prefix()
            )]
        );
        let survey = survey(h).unwrap();
        assert_eq!(survey.iter().filter(|(_, _, s)| s.retired.is_some()).count(), 2);
    }
}
