//! P3 local-first Xiaomi Cloud domain models & authorization gates.
//!
//! No unauthorized cloud requests, no credential scraping, no embedded secrets,
//! no fake locations, no silent browser embeds. Cloud scopes must be legally
//! approved before network adapters are enabled.

pub mod find_device;
pub mod gallery;
pub mod notes;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudServiceKind {
    Gallery,
    Notes,
    FindDevice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudAuthState {
    NotAuthorized { reason: String },
    ScopeApprovalRequired { scope_id: String, detail: String },
    RegionUnsupported { region: String },
    Authorized,
}

impl CloudAuthState {
    pub fn gallery_default() -> Self {
        Self::ScopeApprovalRequired {
            scope_id: "11000".into(),
            detail: "公开 OAuth 权限表含 11000（云相册数据），但需高级权限审批且公开文档无完整资源 API 契约；未确认纯桌面 PKCE 换码支持".into(),
        }
    }

    pub fn notes_default() -> Self {
        Self::NotAuthorized {
            reason: "公开 OAuth 权限表未列出云笔记权限（12001 仅应用数据存储）；遵循用户协议 §3.1.5，当前仅提供本地 Markdown 笔记模型".into(),
        }
    }

    pub fn find_device_default() -> Self {
        Self::NotAuthorized {
            reason: "公开 OAuth 权限表未列出查找设备权限；无授权时不发送远程指令、不伪造位置、不加载地图瓦片".into(),
        }
    }
}

impl CloudServiceKind {
    /// The registered login requests only openid. It cannot authorize cloud data.
    pub fn blocked_reason(&self, signed_in: bool) -> &'static str {
        match (self, signed_in) {
            (Self::Gallery, false) => {
                "需登录小米账号并获得相册数据权限。当前无法读取或下载云照片。"
            }
            (Self::Gallery, true) => "已验证账号，尚未获批云相册权限 11000 或接通相册接口。",
            (Self::Notes, _) => "云笔记同步未接通。此电脑上的笔记只保存在本地。",
            (Self::FindDevice, false) => "需登录小米账号并验证本人设备。定位和远程操作均未启用。",
            (Self::FindDevice, true) => "尚未接通受信任设备验证和定位服务。远程操作已停用。",
        }
    }
}
