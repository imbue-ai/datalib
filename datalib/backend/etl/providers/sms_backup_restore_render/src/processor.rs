//! The render step for the sms_backup_restore source, as its planner
//! gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_sms_backup_restore_config::SmsBackupRestoreRenderConfig;

use crate::organize::Sms;

pub fn plan_render(
    ctx: PlanContext,
    config: SmsBackupRestoreRenderConfig,
) -> Result<Box<dyn Source>> {
    Ok(Box::new(Sms {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
