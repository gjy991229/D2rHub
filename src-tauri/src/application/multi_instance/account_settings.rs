use crate::domain::account::AccountMeta;
use crate::error::AppError;

use super::{AccountLeaseManager, AccountSettingsPreferenceRepository};

/// Controls whether an account uses its private game-settings snapshot.
///
/// Enabling fails closed unless the adapter confirms that a real, non-empty
/// snapshot exists. Disabling does not delete the snapshot, preserving the
/// user's ability to turn it back on later.
pub struct AccountSettingsPreferenceService<'a> {
    accounts: &'a dyn AccountSettingsPreferenceRepository,
    leases: &'a AccountLeaseManager,
}

impl<'a> AccountSettingsPreferenceService<'a> {
    pub fn new(
        accounts: &'a dyn AccountSettingsPreferenceRepository,
        leases: &'a AccountLeaseManager,
    ) -> Self {
        Self { accounts, leases }
    }

    pub fn set_customized(&self, account_id: &str, customized: bool) -> Result<(), AppError> {
        self.set_or_initialize(account_id, customized, |_| {
            Err(AppError::FileError("账号 Settings.json 不存在".into()))
        })
    }

    /// Keep the existence check and first-time initialization under one account lease.
    /// The initializer commits both the new snapshot and its enabled flag atomically.
    pub fn set_or_initialize(
        &self,
        account_id: &str,
        customized: bool,
        initialize: impl FnOnce(&AccountMeta) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        let _lease = self.leases.try_acquire(account_id)?;
        let mut account = self.accounts.load(account_id)?;
        if customized && !self.accounts.has_complete_snapshot(account_id)? {
            return initialize(&account);
        }
        account.has_customized_settings = customized;
        self.accounts.save(&account)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::AccountSettingsPreferenceService;
    use crate::application::multi_instance::{
        AccountLeaseManager, AccountRepository, AccountSettingsPreferenceRepository,
    };
    use crate::domain::account::AccountMeta;
    use crate::error::AppError;

    struct FakeRepository {
        account: Mutex<AccountMeta>,
        snapshot_result: Result<bool, AppError>,
        snapshot_checks: Mutex<usize>,
        saves: Mutex<usize>,
    }

    impl FakeRepository {
        fn new(snapshot_result: Result<bool, AppError>) -> Self {
            Self {
                account: Mutex::new(AccountMeta::new("acount1")),
                snapshot_result,
                snapshot_checks: Mutex::new(0),
                saves: Mutex::new(0),
            }
        }
    }

    impl AccountRepository for FakeRepository {
        fn load(&self, account_id: &str) -> Result<AccountMeta, AppError> {
            let account = self.account.lock().unwrap();
            if account.id.eq_ignore_ascii_case(account_id) {
                Ok(account.clone())
            } else {
                Err(AppError::AccountNotFound(account_id.to_string()))
            }
        }

        fn save(&self, account: &AccountMeta) -> Result<(), AppError> {
            *self.saves.lock().unwrap() += 1;
            *self.account.lock().unwrap() = account.clone();
            Ok(())
        }
    }

    impl AccountSettingsPreferenceRepository for FakeRepository {
        fn has_complete_snapshot(&self, _account_id: &str) -> Result<bool, AppError> {
            *self.snapshot_checks.lock().unwrap() += 1;
            self.snapshot_result.clone()
        }
    }

    #[test]
    fn enabling_requires_a_complete_snapshot_before_saving() {
        let repository = FakeRepository::new(Err(AppError::ConfigReadError(
            "snapshot is empty".to_string(),
        )));
        let leases = AccountLeaseManager::default();
        let service = AccountSettingsPreferenceService::new(&repository, &leases);

        assert!(service
            .set_or_initialize("acount1", true, |_| panic!("must preserve corrupt data"))
            .is_err());
        assert_eq!(*repository.snapshot_checks.lock().unwrap(), 1);
        assert_eq!(*repository.saves.lock().unwrap(), 0);
        assert!(!repository.account.lock().unwrap().has_customized_settings);
        assert!(leases.is_empty());
    }

    #[test]
    fn reenabling_restores_only_the_preference_instead_of_reimporting() {
        let repository = FakeRepository::new(Ok(true));
        let leases = AccountLeaseManager::default();
        let service = AccountSettingsPreferenceService::new(&repository, &leases);
        service
            .set_or_initialize("acount1", true, |_| {
                panic!("must preserve private settings")
            })
            .unwrap();
        assert!(repository.account.lock().unwrap().has_customized_settings);
        assert_eq!(*repository.saves.lock().unwrap(), 1);
    }

    #[test]
    fn missing_snapshot_can_only_be_initialized_under_the_account_lease() {
        let repository = FakeRepository::new(Ok(false));
        let leases = AccountLeaseManager::default();
        let service = AccountSettingsPreferenceService::new(&repository, &leases);
        assert!(service.set_customized("acount1", true).is_err());
        let mut initialized = false;
        service
            .set_or_initialize("acount1", true, |account| {
                assert!(leases.try_acquire(&account.id).is_err());
                initialized = true;
                Ok(())
            })
            .unwrap();
        assert!(initialized);
        assert!(leases.is_empty());
        assert_eq!(*repository.saves.lock().unwrap(), 0);
    }

    #[test]
    fn disabling_preserves_the_snapshot_and_only_changes_metadata() {
        let repository = FakeRepository::new(Ok(true));
        repository.account.lock().unwrap().has_customized_settings = true;
        let leases = AccountLeaseManager::default();
        let service = AccountSettingsPreferenceService::new(&repository, &leases);

        service.set_customized("acount1", false).unwrap();

        assert_eq!(*repository.snapshot_checks.lock().unwrap(), 0);
        assert_eq!(*repository.saves.lock().unwrap(), 1);
        assert!(!repository.account.lock().unwrap().has_customized_settings);
        assert!(leases.is_empty());
    }

    #[test]
    fn a_conflicting_operation_prevents_snapshot_checks_and_writes() {
        let repository = FakeRepository::new(Ok(true));
        let leases = AccountLeaseManager::default();
        let blocker = leases.try_acquire("acount1").unwrap();
        let service = AccountSettingsPreferenceService::new(&repository, &leases);

        assert!(service.set_customized("ACOUNT1", true).is_err());
        assert_eq!(*repository.snapshot_checks.lock().unwrap(), 0);
        assert_eq!(*repository.saves.lock().unwrap(), 0);
        drop(blocker);
    }
}
