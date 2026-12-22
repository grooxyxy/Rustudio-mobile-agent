//! Engine API domain: services (core engine services). See crates/rustudio-engine/src/domains/mod.rs
//! for the hook contract and checks/parity/services.md for what was measured.
//!
//! Every behaviour here was checked against Studio 0.744 in an offline Studio, in
//! a Run test from a server Script unless noted. Where Studio has no real
//! backend in a Play test, this does what Studio does there:
//! - capability-gated members raise Studio's own capability error
//!   ("The current thread cannot call 'X' (lacking capability InternalTest)"):
//!   RunService.FrameNumber/RunState, Stats' Harmony and per-category memory
//!   calls, ScriptContext coverage, AnalyticsService.GetDurationLoggerTimestamp,
//!   UniqueIdLookupService, CustomLog.
//! - switched-off features give Studio's message: CollectionService
//!   collections, ScriptService:ResolveModulePath, HttpRbxApiService,
//!   SavePlace on an unpublished place.
//! - AnalyticsService sends nothing (a Play test has no analytics backend)
//!   but checks its player argument as Studio does.
//! Logger objects are parentless instances of class Logger (Studio's are
//! plain Objects, so `typeof` says "Instance" here, not "Object").

#![allow(unused_imports, unused_variables)]

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use mlua::{Function, Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};

use crate::runtime::*;

#[path = "services_core.rs"]
mod core_members;
#[path = "services_encoding.rs"]
pub(crate) mod encoding;
#[path = "services_http.rs"]
mod http;
#[path = "services_reflect.rs"]
pub(crate) mod reflect;
#[path = "services_stream.rs"]
pub mod stream;

pub const METHODS: &[(&str, &str)] = &[
    ("IsPropertyModified", "Instance"),
    ("ResetPropertyToDefault", "Instance"),
    ("GetStyled", "Instance"),
    ("GetStyledPropertyChangedSignal", "Instance"),
    ("QueryDescendants", "Instance"),
    ("GetMessage", "DataModel"),
    ("GetRemoteBuildMode", "DataModel"),
    ("IsGearTypeAllowed", "DataModel"),
    ("DefineFastFlag", "DataModel"),
    ("DefineFastInt", "DataModel"),
    ("DefineFastString", "DataModel"),
    ("GetFastFlag", "DataModel"),
    ("GetFastInt", "DataModel"),
    ("GetFastString", "DataModel"),
    ("GetEngineFeature", "DataModel"),
    ("SetFlagVersion", "DataModel"),
    ("GetPlaySessionId", "DataModel"),
    ("AddCoreScriptLocal", "ScriptContext"),
    ("LoadLocalAsset", "InsertService"),
    ("GetLocalFileContents", "InsertService"),
    ("GetPlatform", "UserInputService"),
    ("GetNotificationTypeList", "GuiService"),
    ("RegisterSetCore", "StarterGui"),
    ("RegisterGetCore", "StarterGui"),
    ("GetRobloxVersion", "RunService"),
    ("GetCoreScriptVersion", "RunService"),
    ("SetRobloxGuiFocused", "RunService"),
    ("GetRobloxGuiFocused", "RunService"),
    // IXPService
    ("ClearCreatorLayers", "IXPService"),
    ("ClearUserLayers", "IXPService"),
    ("GetBrowserTrackerLayerLoadingStatus", "IXPService"),
    ("GetBrowserTrackerLayerVariables", "IXPService"),
    ("GetBrowserTrackerStatusForLayer", "IXPService"),
    ("GetCreatorLayerLoadingStatus", "IXPService"),
    ("GetCreatorLayerVariables", "IXPService"),
    ("GetCreatorStatusForLayer", "IXPService"),
    ("GetRegisteredCreatorLayersToStatus", "IXPService"),
    ("GetRegisteredUserLayersToStatus", "IXPService"),
    ("GetUserLayerLoadingStatus", "IXPService"),
    ("GetUserLayerVariables", "IXPService"),
    ("GetUserStatusForLayer", "IXPService"),
    ("InitializeCreatorLayers", "IXPService"),
    ("InitializeUserLayers", "IXPService"),
    ("LogBrowserTrackerLayerExposure", "IXPService"),
    ("LogCreatorLayerExposure", "IXPService"),
    ("LogFlagLinkedUserLayerExposure", "IXPService"),
    ("LogUserLayerExposure", "IXPService"),
    ("RegisterCreatorLayers", "IXPService"),
    ("RegisterUserLayers", "IXPService"),
    // MemStorageService
    ("Bind", "MemStorageService"),
    ("BindAndFire", "MemStorageService"),
    ("Call", "MemStorageService"),
    ("Fire", "MemStorageService"),
    ("GetItem", "MemStorageService"),
    ("HasItem", "MemStorageService"),
    ("RemoveItem", "MemStorageService"),
    ("SetItem", "MemStorageService"),
    ("Disconnect", "MemStorageConnection"),
    // RbxAnalyticsService
    ("AddGlobalPointsField", "RbxAnalyticsService"),
    ("AddGlobalPointsTag", "RbxAnalyticsService"),
    ("DEPRECATED_TrackEvent", "RbxAnalyticsService"),
    ("DEPRECATED_TrackEventWithArgs", "RbxAnalyticsService"),
    ("GetClientId", "RbxAnalyticsService"),
    ("GetPlaySessionId", "RbxAnalyticsService"),
    ("GetSessionId", "RbxAnalyticsService"),
    ("ReleaseRBXEventStream", "RbxAnalyticsService"),
    ("RemoveGlobalPointsField", "RbxAnalyticsService"),
    ("RemoveGlobalPointsTag", "RbxAnalyticsService"),
    ("ReportCounter", "RbxAnalyticsService"),
    ("ReportInfluxSeries", "RbxAnalyticsService"),
    ("ReportStats", "RbxAnalyticsService"),
    ("ReportToDiagByCountryCode", "RbxAnalyticsService"),
    ("SendEventDeferred", "RbxAnalyticsService"),
    ("SendEventImmediately", "RbxAnalyticsService"),
    ("SetRBXEvent", "RbxAnalyticsService"),
    ("SetRBXEventStream", "RbxAnalyticsService"),
    ("TrackEvent", "RbxAnalyticsService"),
    ("TrackEventWithArgs", "RbxAnalyticsService"),
    ("UpdateHeartbeatObject", "RbxAnalyticsService"),
    // SessionService
    ("AcquireContextFocus", "SessionService"),
    ("GenerateSessionInfoString", "SessionService"),
    ("GetBreadcrumbs", "SessionService"),
    ("GetCreatedTimestampUtcMs", "SessionService"),
    ("GetHistory", "SessionService"),
    ("GetMetadata", "SessionService"),
    ("GetRootSID", "SessionService"),
    ("GetSessionID", "SessionService"),
    ("GetSessionTag", "SessionService"),
    ("IsContextFocused", "SessionService"),
    ("ReleaseContextFocus", "SessionService"),
    ("RemoveMetadata", "SessionService"),
    ("RemoveSession", "SessionService"),
    ("RemoveSessionsWithMetadataKey", "SessionService"),
    ("ReplaceSession", "SessionService"),
    ("SessionExists", "SessionService"),
    ("SetMetadata", "SessionService"),
    ("SetSession", "SessionService"),
    // ExperienceService
    ("ConsumePendingExperienceLeaveWithReason", "ExperienceService"),
    ("ExecuteCrossExperienceCall", "ExperienceService"),
    ("GetFollowUserId", "ExperienceService"),
    ("GetPendingJoinAttempt", "ExperienceService"),
    ("GetPlaceJoinState", "ExperienceService"),
    ("GetQueuePosition", "ExperienceService"),
    ("IsInExperience", "ExperienceService"),
    ("LaunchExperience", "ExperienceService"),
    ("LaunchExperienceFromSource", "ExperienceService"),
    ("LaunchExperienceFromSourceWithCallback", "ExperienceService"),
    ("LeaveExperienceWithReason", "ExperienceService"),
    ("RegisterForExperienceJoin", "ExperienceService"),
    ("RegisterForExperienceLeave", "ExperienceService"),
    ("StartCrossExperience", "ExperienceService"),
    ("StopCrossExperience", "ExperienceService"),
    // PolicyService / SafetyService / PermissionsService / UserGameSettings
    ("GetPolicyInfoForServerRobloxOnlyAsync", "PolicyService"),
    ("DecodeAvatarMovementProto", "SafetyService"),
    ("ReportBuildUIClose", "SafetyService"),
    ("ReportBuildUIOpen", "SafetyService"),
    ("ReportCapturesUIClose", "SafetyService"),
    ("ReportCapturesUIOpen", "SafetyService"),
    ("ReportChatLineReportingClose", "SafetyService"),
    ("ReportChatLineReportingOpen", "SafetyService"),
    ("ReportChatSuspensionDialogClose", "SafetyService"),
    ("ReportChatSuspensionDialogOpen", "SafetyService"),
    ("ReportMenuTabClose", "SafetyService"),
    ("ReportMenuTabOpen", "SafetyService"),
    ("ReportPartyChatWindowClose", "SafetyService"),
    ("ReportPartyChatWindowOpen", "SafetyService"),
    ("TakeScreenshot", "SafetyService"),
    ("GetIsThirdPartyAssetAllowed", "PermissionsService"),
    ("GetIsThirdPartyPurchaseAllowed", "PermissionsService"),
    ("GetIsThirdPartyTeleportAllowed", "PermissionsService"),
    ("GetPermissions", "PermissionsService"),
    ("SetPermissions", "PermissionsService"),
    ("GetDefaultFramerateCap", "UserGameSettings"),
    ("GetTutorialState", "UserGameSettings"),
    ("ResetOnboardingCompleted", "UserGameSettings"),
    ("SetTutorialState", "UserGameSettings"),
    // ThirdPartyUserService
    ("GetUserPlatformName", "ThirdPartyUserService"),
    ("GetVoiceChatRestrictionStatus", "ThirdPartyUserService"),
    ("HaveActiveUser", "ThirdPartyUserService"),
    ("IsAccountSwitchingSupported", "ThirdPartyUserService"),
    ("IsChatRestrictionSupported", "ThirdPartyUserService"),
    ("IsSingleSignOnSupported", "ThirdPartyUserService"),
    ("ShowAccountPicker", "ThirdPartyUserService"),
    // NotificationService
    ("ActionEnabled", "NotificationService"),
    ("ActionTaken", "NotificationService"),
    ("CancelAllNotification", "NotificationService"),
    ("CancelNotification", "NotificationService"),
    ("ScheduleNotification", "NotificationService"),
    ("SubscribeToRccEventNamespace", "NotificationService"),
    ("SubscribeToTopic", "NotificationService"),
    ("SwitchedToAppShellFeature", "NotificationService"),
    ("UnsubscribeFromTopic", "NotificationService"),
    ("GetScheduledNotifications", "NotificationService"),
    // AdService CoreScript members
    ("GetAdTeleportInfo", "AdService"),
    ("GetReportAdInfo", "AdService"),
    ("GetUniversalAppAdsEligibility", "AdService"),
    ("HandleWhyThisAdClicked", "AdService"),
    ("HideEudsaDisclosure", "AdService"),
    ("IsAdLoaded", "AdService"),
    ("OnDemandVideoCompleteFromUI", "AdService"),
    ("ReturnToPublisherExperience", "AdService"),
    ("SetAdGuiInteractivityHandlerInitialized", "AdService"),
    ("SubmitAdNotification", "AdService"),
    ("GetAdAvailabilityNowForUniverseAsync", "AdService"),
    // AchievementService
    ("IsAvailable", "AchievementService"),
    ("GrantAchievement", "AchievementService"),
    ("HasAchieved", "AchievementService"),
    // Animator CoreScript members
    ("GetPlayingAnimationTracksCoreScript", "Animator"),
    ("LoadAnimationCoreScript", "Animator"),
    ("StepAnimationsInternal", "Animator"),
    ("SynchronizeWith", "Animator"),
    // CaptureService CoreScript members
    ("CanCaptureVideo", "CaptureService"),
    ("DeleteCapture", "CaptureService"),
    ("DeleteVideoCapture", "CaptureService"),
    ("GetScreenshotCaptureObject", "CaptureService"),
    ("IsCapturingVideo", "CaptureService"),
    ("OnCaptureBegan", "CaptureService"),
    ("OnCaptureEnded", "CaptureService"),
    ("OnCaptureObjectShared", "CaptureService"),
    ("OnCapturePermissionsPromptFinished", "CaptureService"),
    ("OnCaptureShared", "CaptureService"),
    ("OnSavePromptFinished", "CaptureService"),
    ("OnSharePromptFinished", "CaptureService"),
    ("OnVideoCaptureShared", "CaptureService"),
    ("PreCaptureShared", "CaptureService"),
    ("PreVideoCaptureShared", "CaptureService"),
    ("RetrieveCaptures", "CaptureService"),
    ("SaveCaptureObjectToExternalStorage", "CaptureService"),
    ("SaveCaptureToExternalStorage", "CaptureService"),
    ("SaveScreenshotCapture", "CaptureService"),
    ("SaveVideoCaptureToExternalStorage", "CaptureService"),
    ("StopVideoCaptureForMCP", "CaptureService"),
    ("StopVideoCaptureInternal", "CaptureService"),
    ("UploadCaptureAndPostMoment", "CaptureService"),
    ("CheckMomentTextStatusAsync", "CaptureService"),
    ("CheckUploadCaptureStatusForSupportTicketAsync", "CaptureService"),
    ("CreatePostAsync", "CaptureService"),
    ("DeleteCapturesAsync", "CaptureService"),
    ("DeleteVideoCaptureAsync", "CaptureService"),
    ("GenerateMomentTextAsync", "CaptureService"),
    ("GetCaptureFilePathAsync", "CaptureService"),
    ("GetCaptureSizeAsync", "CaptureService"),
    ("GetCaptureStorageSizeAsync", "CaptureService"),
    ("GetCaptureUploadDataAsync", "CaptureService"),
    ("SaveCapturesToExternalStorageAsync", "CaptureService"),
    ("StartUploadCaptureForSupportTicketAsync", "CaptureService"),
    ("StartVideoCaptureForMCPAsync", "CaptureService"),
    ("StartVideoCaptureInternalAsync", "CaptureService"),
    ("UploadPostAsync", "CaptureService"),
    // HttpService / HttpRequest CoreScript members
    ("RequestInternal", "HttpService"),
    ("GetHttpEnabled", "HttpService"),
    ("SetHttpEnabled", "HttpService"),
    ("GetUserAgent", "HttpService"),
    ("JSONDecodeAsync", "HttpService"),
    ("JSONEncodeAsync", "HttpService"),
    ("Start", "HttpRequest"),
    ("Cancel", "HttpRequest"),
    // TextService measurement
    ("GetTextSize", "TextService"),
    ("GetTextBoundsAsync", "TextService"),
    ("GetTextSizeOffsetAsync", "TextService"),
    // DataModel / AvatarEditorService / GenericChallengeService CoreScript members
    ("OpenScreenshotsFolder", "DataModel"),
    ("BustAvatarFetchCache", "AvatarEditorService"),
    ("NoPromptApplyProfileConfiguration", "AvatarEditorService"),
    ("NoPromptCreateOutfit", "AvatarEditorService"),
    ("NoPromptDeleteOutfit", "AvatarEditorService"),
    ("NoPromptRenameOutfit", "AvatarEditorService"),
    ("NoPromptSaveAvatar", "AvatarEditorService"),
    ("NoPromptSaveAvatarThumbnailCustomization", "AvatarEditorService"),
    ("NoPromptSetFavorite", "AvatarEditorService"),
    ("NoPromptUpdateOutfit", "AvatarEditorService"),
    ("PerformCreateOutfitWithDescription", "AvatarEditorService"),
    ("PerformDeleteOutfit", "AvatarEditorService"),
    ("PerformRenameOutfit", "AvatarEditorService"),
    ("PerformSaveAvatarWithDescription", "AvatarEditorService"),
    ("PerformSetFavorite", "AvatarEditorService"),
    ("PerformUpdateOutfit", "AvatarEditorService"),
    ("SetAllowInventoryReadAccess", "AvatarEditorService"),
    ("SignalCreateOutfitFailed", "AvatarEditorService"),
    ("SignalCreateOutfitPermissionDenied", "AvatarEditorService"),
    ("SignalDeleteOutfitFailed", "AvatarEditorService"),
    ("SignalDeleteOutfitPermissionDenied", "AvatarEditorService"),
    ("SignalRenameOutfitFailed", "AvatarEditorService"),
    ("SignalRenameOutfitPermissionDenied", "AvatarEditorService"),
    ("SignalSaveAvatarFailed", "AvatarEditorService"),
    ("SignalSaveAvatarPermissionDenied", "AvatarEditorService"),
    ("SignalSetFavoriteFailed", "AvatarEditorService"),
    ("SignalSetFavoritePermissionDenied", "AvatarEditorService"),
    ("SignalUpdateOutfitFailed", "AvatarEditorService"),
    ("SignalUpdateOutfitPermissionDenied", "AvatarEditorService"),
    ("refreshAvatarThumbnails", "AvatarEditorService"),
    ("SignalChallengeAbandoned", "GenericChallengeService"),
    ("SignalChallengeCompleted", "GenericChallengeService"),
    ("SignalChallengeInvalidated", "GenericChallengeService"),
    ("SignalChallengeLoaded", "GenericChallengeService"),
    ("SignalChallengeRequired", "GenericChallengeService"),
    // AvatarChatService / VideoCaptureService / CoreGui / EventIngestService / SocialService / GroupService / AvatarCreationService / MarketplaceService
    ("DebugCounterGet", "AvatarChatService"),
    ("EnableVoice", "AvatarChatService"),
    ("IsEnabled", "AvatarChatService"),
    ("IsPlaceEnabled", "AvatarChatService"),
    ("IsUniverseEnabled", "AvatarChatService"),
    ("PollClientFeatures", "AvatarChatService"),
    ("PollServerFeatures", "AvatarChatService"),
    ("deviceMeetsRequirementsForFeature", "AvatarChatService"),
    ("GetClientFeaturesAsync", "AvatarChatService"),
    ("GetServerFeaturesAsync", "AvatarChatService"),
    ("GetCameraDevices", "VideoCaptureService"),
    ("SetUserGuiRendering", "CoreGui"),
    ("TakeScreenshot", "CoreGui"),
    ("ToggleRecording", "CoreGui"),
    ("SendEventDeferred", "EventIngestService"),
    ("SendEventImmediately", "EventIngestService"),
    ("SetRBXEvent", "EventIngestService"),
    ("SetRBXEventStream", "EventIngestService"),
    ("InvokeGameInvitePromptClosed", "SocialService"),
    ("InvokeIrisInvite", "SocialService"),
    ("InvokeIrisInvitePromptClosed", "SocialService"),
    ("InvokeShareSheetClosed", "SocialService"),
    ("PromptRsvpToEventCompleted", "SocialService"),
    ("SignalFeedbackSubmissionCompleted", "SocialService"),
    ("SignalFeedbackSubmissionPermissionDenied", "SocialService"),
    ("UpdatePlayerPartyData", "SocialService"),
    ("PromptJoinCompleted", "GroupService"),
    ("DeserializeAvatarModel", "AvatarCreationService"),
    ("HandleSelfieConsentResult", "AvatarCreationService"),
    ("HandleSelfieQRResult", "AvatarCreationService"),
    ("CreateCageMeshPartsWithScaleForExportAsync", "AvatarCreationService"),
    ("ClearProductInfoCaches", "MarketplaceService"),
    ("IsPurchaseSimulated", "MarketplaceService"),
    ("PlayerCanMakePurchases", "MarketplaceService"),
    ("PrepareCollectiblesPurchase", "MarketplaceService"),
    ("PromptCollectiblesPurchase", "MarketplaceService"),
    ("PromptNativePurchase", "MarketplaceService"),
    ("PromptNativePurchaseWithLocalPlayer", "MarketplaceService"),
    ("PromptNativePurchaseWithLocalPlayerWithPaymentSessionId", "MarketplaceService"),
    ("PromptNativePurchaseWithPaymentSessionId", "MarketplaceService"),
    ("PromptRobloxPurchase", "MarketplaceService"),
    ("PromptThirdPartyPurchase", "MarketplaceService"),
    ("RedeemGamePassFreeTrial", "MarketplaceService"),
    ("RefreshBulkPurchase", "MarketplaceService"),
    ("ReportAssetSale", "MarketplaceService"),
    ("ReportRobuxUpsellStarted", "MarketplaceService"),
    ("SignalAssetTypePurchased", "MarketplaceService"),
    ("SignalCheckPlayerHasRobloxSubscription", "MarketplaceService"),
    ("SignalClientPurchaseSuccess", "MarketplaceService"),
    ("SignalMockPurchasePremium", "MarketplaceService"),
    ("SignalMockPurchaseRobloxSubscription", "MarketplaceService"),
    ("SignalPromptBulkPurchaseFinished", "MarketplaceService"),
    ("SignalPromptBundlePurchaseFinished", "MarketplaceService"),
    ("SignalPromptGamePassPurchaseFinished", "MarketplaceService"),
    ("SignalPromptPremiumPurchaseFinished", "MarketplaceService"),
    ("SignalPromptProductPurchaseFinished", "MarketplaceService"),
    ("SignalPromptPurchaseFinished", "MarketplaceService"),
    ("SignalPromptRobloxSubscriptionPurchaseFinished", "MarketplaceService"),
    ("SignalPromptSubscriptionPurchaseFinished", "MarketplaceService"),
    ("SignalRobuxTransferCompleted", "MarketplaceService"),
    ("SignalServerLuaDialogClosed", "MarketplaceService"),
    ("SignalUserSubscriptionStatusChanged", "MarketplaceService"),
    ("GetAvailableSubscriptionProductsAsync", "MarketplaceService"),
    ("GetRobuxBalance", "MarketplaceService"),
    ("GetSubscriptionPurchaseInfoAsync", "MarketplaceService"),
    ("GetUserSubscriptionDetailsInternalAsync", "MarketplaceService"),
    ("PerformBulkPurchase", "MarketplaceService"),
    ("PerformCancelSubscription", "MarketplaceService"),
    ("PerformPurchase", "MarketplaceService"),
    ("PerformPurchaseV2", "MarketplaceService"),
    ("PerformSubscriptionPurchase", "MarketplaceService"),
    ("PerformSubscriptionPurchaseV2", "MarketplaceService"),
    ("PerformSubscriptionPurchaseV3Async", "MarketplaceService"),
    ("PerformSubscriptionPurchaseWithRobuxAsync", "MarketplaceService"),
    // PlayerScripts / TelemetryService CoreScript members
    ("GetRegisteredComputerCameraMovementModes", "PlayerScripts"),
    ("GetRegisteredComputerMovementModes", "PlayerScripts"),
    ("GetRegisteredTouchCameraMovementModes", "PlayerScripts"),
    ("GetRegisteredTouchMovementModes", "PlayerScripts"),
    ("LogCounter", "TelemetryService"),
    ("LogDurationEvent", "TelemetryService"),
    ("LogDurationEventWithTimestamp", "TelemetryService"),
    ("LogEvent", "TelemetryService"),
    ("LogStat", "TelemetryService"),
    ("AcquireFocus", "AudioFocusService"),
    ("GetFocusedContextId", "AudioFocusService"),
    ("GetRegisteredContexts", "AudioFocusService"),
    ("RegisterContextIdFromLua", "AudioFocusService"),
    ("RequestFocus", "AudioFocusService"),
    ("GetInputDevice", "SoundService"),
    ("GetInputDevices", "SoundService"),
    ("GetOutputDevice", "SoundService"),
    ("GetOutputDevices", "SoundService"),
    ("SetOutputDevice", "SoundService"),
    ("GetRecordingDevices", "SoundService"),
    ("SetRecordingDevice", "SoundService"),
    ("SetSoundEnabled", "SoundService"),
    ("GetAudioApiByDefault", "SoundService"),
    ("SetAudioApiByDefault", "SoundService"),
    ("GetPeakLevel", "SoundService"),
    ("GetListenerWorldCFrame", "SoundService"),
    ("GetAudioInstances", "SoundService"),
    ("GetSoundMemoryData", "SoundService"),
    ("GetIsMaterialActionAsToolEnabled", "MaterialService"),
    ("GetMaterialOverrideChanged", "MaterialService"),
    ("GetOverrideStatus", "MaterialService"),
    ("SetCurrentMaterial", "MaterialService"),
    ("ToggleMaterialFillToolEnabled", "MaterialService"),
    ("GetMaxQualityLevel", "RenderSettings"),
    ("GetMessageId", "MessageBusService"),
    ("GetProtocolMethodRequestMessageId", "MessageBusService"),
    ("GetProtocolMethodResponseMessageId", "MessageBusService"),
    ("Subscribe", "MessageBusService"),
    ("SubscribeToProtocolMethodRequest", "MessageBusService"),
    ("SubscribeToProtocolMethodResponse", "MessageBusService"),
    ("Publish", "MessageBusService"),
    ("GetLast", "MessageBusService"),
    ("Call", "MessageBusService"),
    ("PublishProtocolMethodRequest", "MessageBusService"),
    ("PublishProtocolMethodResponse", "MessageBusService"),
    ("SetRequestHandler", "MessageBusService"),
    ("MakeRequest", "MessageBusService"),
    ("Disconnect", "MessageBusConnection"),
    ("GetItem", "LocalStorageService"),
    ("SetItem", "LocalStorageService"),
    ("Flush", "LocalStorageService"),
    ("WhenLoaded", "LocalStorageService"),
    ("BindToSimulation", "RunService"),
    ("UnbindFromSimulation", "RunService"),
    ("BindToAnimation", "RunService"),
    ("GetPredictionStatus", "RunService"),
    ("IsResimulating", "RunService"),
    ("SetPredictionMode", "RunService"),
    ("ClearOutput", "LogService"),
    ("ExecuteScript", "LogService"),
    ("GetHttpResultHistory", "LogService"),
    ("GetLogHistory", "LogService"),
    ("GetLogger", "LogService"),
    ("Info", "LogService"),
    ("Log", "LogService"),
    ("Output", "LogService"),
    ("RequestHttpResultApproved", "LogService"),
    ("RequestServerHttpResult", "LogService"),
    ("RequestServerOutput", "LogService"),
    ("Warn", "LogService"),
    ("RequestServerStats", "ClientReplicator"),
    ("GetLogger", "Logger"),
    ("Info", "Logger"),
    ("Log", "Logger"),
    ("Output", "Logger"),
    ("Warn", "Logger"),
    ("EnableCoverage", "ScriptContext"),
    ("GetCoverageStats", "ScriptContext"),
    ("GetBrowserTrackerId", "Stats"),
    ("GetHarmonyQualityLevel", "Stats"),
    ("GetMemoryCategoryNames", "Stats"),
    ("GetMemoryUsageMbAllCategories", "Stats"),
    ("GetMemoryUsageMbAllCategoriesFiltered", "Stats"),
    ("GetMemoryUsageMbFiltered", "Stats"),
    ("GetMemoryUsageMbForTag", "Stats"),
    ("GetTotalMemoryUsageMb", "Stats"),
    ("ResetHarmonyMemoryTarget", "Stats"),
    ("SetHarmonyMemoryTarget", "Stats"),
    ("GetValue", "StatsItem"),
    ("GetValueString", "StatsItem"),
    ("CreateCollection", "CollectionService"),
    ("GetCollection", "CollectionService"),
    ("GetCollections", "CollectionService"),
    ("SmoothDamp", "TweenService"),
    ("CreateWebStreamClient", "HttpService"),
    ("GetSecret", "HttpService"),
    ("Base64Decode", "EncodingService"),
    ("Base64Encode", "EncodingService"),
    ("CompressBuffer", "EncodingService"),
    ("ComputeBufferHash", "EncodingService"),
    ("ComputeStringHash", "EncodingService"),
    ("DecompressBuffer", "EncodingService"),
    ("GetDecompressedBufferSize", "EncodingService"),
    ("GetClass", "ReflectionService"),
    ("GetClasses", "ReflectionService"),
    ("GetEventsOfClass", "ReflectionService"),
    ("GetMethodsOfClass", "ReflectionService"),
    ("GetPropertiesOfClass", "ReflectionService"),
    ("FireCustomEvent", "AnalyticsService"),
    ("FireEvent", "AnalyticsService"),
    ("FireInGameEconomyEvent", "AnalyticsService"),
    ("FireLogEvent", "AnalyticsService"),
    ("FirePlayerProgressionEvent", "AnalyticsService"),
    ("GetDurationLoggerTimestamp", "AnalyticsService"),
    ("LogCustomEvent", "AnalyticsService"),
    ("LogEconomyEvent", "AnalyticsService"),
    ("LogFunnelStepEvent", "AnalyticsService"),
    ("LogJourneyEvent", "AnalyticsService"),
    ("LogOnboardingFunnelStepEvent", "AnalyticsService"),
    ("LogProgressionCompleteEvent", "AnalyticsService"),
    ("LogProgressionEvent", "AnalyticsService"),
    ("LogProgressionFailEvent", "AnalyticsService"),
    ("LogProgressionStartEvent", "AnalyticsService"),
    ("Close", "CustomLog"),
    ("GetLogPath", "CustomLog"),
    ("Open", "CustomLog"),
    ("WriteAppend", "CustomLog"),
    ("GetAttachedReceivers", "CustomEvent"),
    ("SetValue", "CustomEvent"),
    ("GetCurrentValue", "CustomEventReceiver"),
    ("IsUserFeatureEnabled", "UserSettings"),
    ("Reset", "UserSettings"),
    ("GetCameraYInvertValue", "UserGameSettings"),
    ("GetOnboardingCompleted", "UserGameSettings"),
    ("InFullScreen", "UserGameSettings"),
    ("InStudioMode", "UserGameSettings"),
    ("SetCameraYInvertVisible", "UserGameSettings"),
    ("SetGamepadCameraSensitivityVisible", "UserGameSettings"),
    ("SetOnboardingCompleted", "UserGameSettings"),
    ("GetFFlag", "GlobalSettings"),
    ("GetFVariable", "GlobalSettings"),
    ("ResolveModulePath", "ScriptService"),
    ("GetOrCreateUniqueIdRemoteCommand", "UniqueIdLookupService"),
    ("GetDataInRange", "MicroProfilerService"),
    ("GetDataSize", "MicroProfilerService"),
    ("ProcessCommand", "MicroProfilerService"),
    ("EndRemoteRomarkTest", "RomarkService"),
    ("SetPrimaryPart", "GeneratedFolder"),
    ("GetServiceVisibility", "ExplorerServiceVisibilityService"),
    ("GetPlayer", "NetworkReplicator"),
    ("EncryptStringForPlayerId", "NetworkServer"),
    // Studio declares IsA on Object: the non-Instance objects (Logger,
    // EditableImage…) have it too (Instances take the core one).
    ("IsA", "Object"),
    ("GetDocumentationUrl", "HttpRbxApiService"),
    ("Send", "WebStreamClient"),
    ("Close", "WebStreamClient"),
];

/// Written in Luau (services.luau) because they yield or throw a table.
pub const LUA_METHODS: &[(&str, &str)] = &[
    ("Error", "LogService"),
    ("Error", "Logger"),
    ("GetLogHistoryAsync", "LogService"),
    ("SavePlace", "DataModel"),
    ("RequestLimitedAsync", "HttpRbxApiService"),
    ("GetAsync", "HttpRbxApiService"),
    ("GetAsyncFullUrl", "HttpRbxApiService"),
    ("PostAsync", "HttpRbxApiService"),
    ("PostAsyncFullUrl", "HttpRbxApiService"),
    ("RequestAsync", "HttpRbxApiService"),
    ("GetPlayerSegmentsAsync", "AnalyticsService"),
    ("SerializeInstancesAsync", "SerializationService"),
    ("DeserializeInstancesAsync", "SerializationService"),
    ("GetAsync", "HttpService"),
    ("PostAsync", "HttpService"),
    ("RequestAsync", "HttpService"),
];

pub const EVENTS: &[(&str, &str)] = &[
    // Fired from the session's output (services `on_leave`), deferred as in Studio.
    ("MessageOut", "LogService"),
    ("HttpResultOut", "LogService"),
    ("OnHttpResultApproved", "LogService"),
    ("ServerMessageOut", "LogService"),
    ("ServerHttpResultOut", "LogService"),
    ("ServerContextOut", "LogService"),
    ("StatsReceived", "ClientReplicator"),
    // Fired at once by the logger's own calls, on it and the loggers above it.
    ("MessageOut", "Logger"),
    // LocalStorageService:SetItem (services_core.luau).
    ("ItemWasSet", "LocalStorageService"),
    // StarterGui:SetCoreGuiEnabled (runtime_ext.rs).
    ("CoreGuiChangedSignal", "StarterGui"),
    ("OnUserLayerLoadingStatusChanged", "IXPService"),
    ("OnBrowserTrackerLayerLoadingStatusChanged", "IXPService"),
    ("OnCreatorLayerLoadingStatusChanged", "IXPService"),
    ("SessionChanged", "SessionService"),
    ("OnContextRegistered", "AudioFocusService"),
    ("OnContextUnregistered", "AudioFocusService"),
    ("OnDeafenVoiceAudio", "AudioFocusService"),
    ("OnUndeafenVoiceAudio", "AudioFocusService"),
    ("DeviceListChanged", "SoundService"),
    ("AudioDeviceInputAdded", "SoundService"),
    ("AudioInstanceAdded", "SoundService"),
    ("MaterialFillToolEnabledChanged", "MaterialService"),
    ("OverrideStatusChanged", "MaterialService"),
    ("OnCrossExperienceStarted", "ExperienceService"),
    ("OnCrossExperienceStopped", "ExperienceService"),
    ("OnNewJoinAttempt", "ExperienceService"),
    ("PlaceJoinStateChanged", "ExperienceService"),
    ("QueuePositionChanged", "ExperienceService"),
    ("ScreenshotContentReady", "SafetyService"),
    ("ScreenshotUploaded", "SafetyService"),
    ("PerformanceStatsVisibleChanged", "UserGameSettings"),
    ("ActiveUserSignedOut", "ThirdPartyUserService"),
    ("RccConnectionChanged", "NotificationService"),
    ("RccEventReceived", "NotificationService"),
    ("Roblox17sConnectionChanged", "NotificationService"),
    ("Roblox17sEventReceived", "NotificationService"),
    ("RobloxConnectionChanged", "NotificationService"),
    ("RobloxEventReceived", "NotificationService"),
    ("TopicNotificationReceived", "NotificationService"),
    ("TopicSubscriptionError", "NotificationService"),
    ("TopicTokenExpiry", "NotificationService"),
    ("AdTeleportEnded", "AdService"),
    ("AdTeleportInitiated", "AdService"),
    ("RewardedVideoAdEnded", "AdService"),
    ("RewardedVideoAdStarted", "AdService"),
    ("ShowDynamicEudsaDisclosure", "AdService"),
    ("ShowReportAdPopup", "AdService"),
    ("adGuiRegisterUI", "AdService"),
    ("AnimationPlayedCoreScript", "Animator"),
    ("AnimationStreamTrackPlayed", "Animator"),
    ("BadgeAwarded", "BadgeService"),
    ("OnBadgeAwarded", "BadgeService"),
    ("CaptureObjectSavedInternal", "CaptureService"),
    ("CaptureSavedInternal", "CaptureService"),
    ("OpenCapturePermissionsPrompt", "CaptureService"),
    ("OpenSaveCapturesPrompt", "CaptureService"),
    ("OpenShareCapturePrompt", "CaptureService"),
    ("UserVideoCaptureFailed", "CaptureService"),
    ("UserVideoCaptureStartFailed", "CaptureService"),
    ("VideoCaptureInProgress", "CaptureService"),
    ("ScreenshotReady", "DataModel"),
    ("ScreenshotSavedToAlbum", "DataModel"),
    ("OpenAllowInventoryReadAccess", "AvatarEditorService"),
    ("OpenPromptCreateOufit", "AvatarEditorService"),
    ("OpenPromptDeleteOutfit", "AvatarEditorService"),
    ("OpenPromptRenameOutfit", "AvatarEditorService"),
    ("OpenPromptSaveAvatar", "AvatarEditorService"),
    ("OpenPromptSetFavorite", "AvatarEditorService"),
    ("OpenPromptUpdateOutfit", "AvatarEditorService"),
    ("PromptApplyProfileConfigurationCompleted", "AvatarEditorService"),
    ("PromptSaveAvatarThumbnailCustomizationCompleted", "AvatarEditorService"),
    ("ChallengeAbandonedEvent", "GenericChallengeService"),
    ("ChallengeCompletedEvent", "GenericChallengeService"),
    ("ChallengeInvalidatedEvent", "GenericChallengeService"),
    ("ChallengeLoadedEvent", "GenericChallengeService"),
    ("ChallengeRequiredEvent", "GenericChallengeService"),
    ("DevicesChanged", "VideoCaptureService"),
    ("Error", "VideoCaptureService"),
    ("Started", "VideoCaptureService"),
    ("Stopped", "VideoCaptureService"),
    ("VideoRecordingChangeRequest", "GameSettings"),
    ("UserGuiRenderingChanged", "CoreGui"),
    ("OpenShareSheetWithLink", "SocialService"),
    ("PlayerPartyDataChanged", "SocialService"),
    ("PromptInviteRequested", "SocialService"),
    ("PromptIrisInviteRequested", "SocialService"),
    ("SelfViewHidden", "SocialService"),
    ("SelfViewVisible", "SocialService"),
    ("ShowPromptFeedbackSubmission", "SocialService"),
    ("ShowPromptFeedbackUnavailable", "SocialService"),
    ("ShowPromptRsvpToEvent", "SocialService"),
    ("ShowJoinPrompt", "GroupService"),
    ("OpenSelfieConsent", "AvatarCreationService"),
    ("OpenSelfieQRCode", "AvatarCreationService"),
    ("UgcValidationFailure", "AvatarCreationService"),
    ("UgcValidationSuccess", "AvatarCreationService"),
    ("ClientLuaDialogRequested", "MarketplaceService"),
    ("ClientPurchaseSuccess", "MarketplaceService"),
    ("GamePassFreeTrialRedeemed", "MarketplaceService"),
    ("NativePurchaseFinished", "MarketplaceService"),
    ("NativePurchaseFinishedV2", "MarketplaceService"),
    ("NativePurchaseFinishedWithLocalPlayer", "MarketplaceService"),
    ("NativePurchaseFinishedWithLocalPlayerV2", "MarketplaceService"),
    ("OpenShopRequested", "MarketplaceService"),
    ("PrepareCollectiblesPurchaseRequested", "MarketplaceService"),
    ("PromptBulkPurchaseRefreshed", "MarketplaceService"),
    ("PromptBulkPurchaseRequested", "MarketplaceService"),
    ("PromptBulkPurchaseRequestedV2", "MarketplaceService"),
    ("PromptBulkPurchaseRequestedV3", "MarketplaceService"),
    ("PromptBundlePurchaseRequested", "MarketplaceService"),
    ("PromptCancelSubscriptionRequested", "MarketplaceService"),
    ("PromptCollectibleBundlePurchaseRequested", "MarketplaceService"),
    ("PromptCollectiblesPurchaseRequested", "MarketplaceService"),
    ("PromptGamePassPurchaseRequested", "MarketplaceService"),
    ("PromptPremiumPurchaseRequested", "MarketplaceService"),
    ("PromptProductPurchaseRequested", "MarketplaceService"),
    ("PromptPurchaseRequested", "MarketplaceService"),
    ("PromptPurchaseRequestedV2", "MarketplaceService"),
    ("PromptRobloxPurchaseRequested", "MarketplaceService"),
    ("PromptRobloxSubscriptionPurchaseRequested", "MarketplaceService"),
    ("PromptRobuxTransferRequested", "MarketplaceService"),
    ("PromptRobuxTransferSubscriptionUpsellRequested", "MarketplaceService"),
    ("PromptSubscriptionPurchaseRequested", "MarketplaceService"),
    ("PromptVIPServerPurchaseRequested", "MarketplaceService"),
    ("RefreshBulkPurchaseRequested", "MarketplaceService"),
    ("RobuxTransferCompleted", "MarketplaceService"),
    ("ServerPurchaseVerification", "MarketplaceService"),
    ("ThirdPartyPurchaseFinished", "MarketplaceService"),
    ("UserSubscriptionStatusChanged", "MarketplaceService"),
    ("ComputerCameraMovementModeRegistered", "PlayerScripts"),
    ("ComputerMovementModeRegistered", "PlayerScripts"),
    ("TouchCameraMovementModeRegistered", "PlayerScripts"),
    ("TouchMovementModeRegistered", "PlayerScripts"),
    // Source links and SetValue (services `newindex`, services.luau).
    ("ReceiverConnected", "CustomEvent"),
    ("ReceiverDisconnected", "CustomEvent"),
    ("EventConnected", "CustomEventReceiver"),
    ("EventDisconnected", "CustomEventReceiver"),
    ("SourceValueChanged", "CustomEventReceiver"),
    // A tag coming into use (services `step`). TagRemoved exists but Studio
    // didn't fire it when the last instance lost the tag (Run test), and
    // neither does this.
    ("TagAdded", "CollectionService"),
    ("TagRemoved", "CollectionService"),
    // GetService making a service / a service leaving (services `step`).
    ("ServiceAdded", "ServiceProvider"),
    ("ServiceRemoving", "ServiceProvider"),
    // Every property change of an instance in the DataModel (`item_changed`).
    ("ItemChanged", "DataModel"),
    // HttpService:CreateWebStreamClient's client, from its connection's
    // thread (services `step` drains them once a frame).
    ("Opened", "WebStreamClient"),
    ("MessageReceived", "WebStreamClient"),
    ("Error", "WebStreamClient"),
    ("Closed", "WebStreamClient"),
    // Never fired in a Play test, in Studio or here: there is nothing to
    // drive them (no fullscreen switch or Studio-mode change in a test
    // session, no live server lifecycle, restarts or memory warnings, the
    // legacy gear-type settings never change, no MicroProfiler capture).
    ("FullscreenChanged", "UserGameSettings"),
    ("StudioModeChanged", "UserGameSettings"),
    ("ServerLifecycleChanged", "DataModel"),
    ("ServerRestartScheduled", "DataModel"),
    ("ServerLowMemoryWarning", "DataModel"),
    ("AllowedGearTypeChanged", "DataModel"),
    ("DataChanged", "MicroProfilerService"),
    // Prediction: nothing is resimulated in rustudio (or in a Studio test),
    // so neither fires. Game scripts may index both, connect to Rollback,
    // but not to Misprediction (PluginOrOpenCloud: crates/rustudio-engine/src/security.rs).
    ("Misprediction", "RunService"),
    ("Rollback", "RunService"),
];

// ------------------------------------------------------------------ state

#[derive(Default)]
struct State {
    /// Session output already turned into history / MessageOut.
    seen: usize,
    /// GetLogHistory: (message, MessageType value, unix time).
    history: Vec<(String, u32, f64)>,
    logger_paths: HashMap<Ref, String>,
    /// CustomEvent → its receivers (Source links), parented or not.
    receivers: HashMap<Ref, Vec<Ref>>,
    http_hint_shown: bool,
    sim_hooked: bool,
    /// The DataModel's services at the last observed tree revision.
    services: Option<((Ref, u64), HashSet<Ref>)>,
    last_step: Option<Instant>,
    frame_time: f64,
    step_started: Option<Instant>,
    heartbeat_time: f64,
    physics_prev: (f64, u64),
    physics_step: f64,
    /// HttpService:CreateWebStreamClient's clients (their objects' Refs).
    streams: Streams,
    /// DataModel:DefineFastFlag and friends (services_core.rs).
    fast_flags: core_members::FastFlags,
}

/// A WebStreamClient: its connection (`stream` module) and state.
struct StreamObj {
    kind: stream::Kind,
    /// The connection, once started (a plugin's HTTP permission prompt
    /// may still be up: `waiting`).
    id: Option<u64>,
    /// Enum.WebStreamClientState: Connecting 0, Open 1, Error 2, Closed 3.
    state: u32,
    /// The script that made it (its plugin's unload closes it).
    owner: Option<Ref>,
    /// (plugin Name, request) while the plugin's HTTP permission is pending.
    waiting: Option<(String, stream::Request)>,
}

#[derive(Default)]
struct Streams(HashMap<Ref, StreamObj>);

impl Drop for Streams {
    /// The VM went away: its connections end.
    fn drop(&mut self) {
        for o in self.0.values() {
            if let Some(id) = o.id {
                stream::forget(id);
            }
        }
    }
}

fn state(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, State>> {
    lua.app_data_mut::<State>().ok_or_else(|| rt_err("services domain not installed"))
}

fn impl_fn(lua: &Lua, name: &str) -> mlua::Result<Function> {
    let t: Table = lua.named_registry_value("svc_impl")?;
    t.get(name)
}

fn lcall(lua: &Lua, name: &str, args: impl mlua::IntoLuaMulti) -> mlua::Result<MultiValue> {
    impl_fn(lua, name)?.call(args)
}

fn ok(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([v]))
}
fn nothing() -> mlua::Result<MultiValue> {
    Ok(MultiValue::new())
}
fn s(lua: &Lua, v: impl AsRef<[u8]>) -> mlua::Result<Value> {
    Ok(Value::String(lua.create_string(v)?))
}

fn capability(what: &str, name: &str, cap: &str) -> mlua::Error {
    rt_err(format!("The current thread cannot {what} '{name}' (lacking capability {cap})"))
}

fn class_of(lua: &Lua, r: Ref) -> mlua::Result<String> {
    Ok(inst_meta(lua, r)?.0)
}

fn rest(args: &MultiValue) -> MultiValue {
    args.iter().skip(1).cloned().collect()
}

/// An argument's buffer bytes, or Studio's "Argument N missing or nil".
fn buffer_arg(args: &MultiValue, i: usize) -> mlua::Result<Vec<u8>> {
    match arg(args, i) {
        Value::Buffer(b) => Ok(b.to_vec()),
        _ => Err(rt_err(format!("Argument {i} missing or nil"))),
    }
}

/// An EnumItem argument of `enum_name` (or its number / name), as its value.
fn enum_arg(args: &MultiValue, i: usize, enum_name: &str) -> mlua::Result<u32> {
    let v = arg(args, i);
    if let Some(e) = opt_ud::<LEnumItem>(&v) {
        if e.enum_type == enum_name {
            return Ok(e.value);
        }
        return Err(rt_err(format!("Unable to cast EnumItem to {enum_name}")));
    }
    let valid = |n: u32| LEnumItem::from_value(enum_name, n).is_some();
    match v {
        Value::Integer(n) if n >= 0 && valid(n as u32) => Ok(n as u32),
        Value::Number(n) if n >= 0.0 && n.fract() == 0.0 && valid(n as u32) => Ok(n as u32),
        Value::Integer(_) | Value::Number(_) => Err(rt_err(format!("Unable to cast double to {enum_name}"))),
        Value::String(st) => {
            let name = st.to_str()?.to_string();
            rustudio_core::doc::db()
                .enums
                .get(enum_name)
                .and_then(|e| e.items.get(name.as_str()).copied())
                .ok_or_else(|| rt_err(format!("Unable to cast string \"{name}\" to {enum_name}")))
        }
        _ => Err(rt_err(format!("Argument {i} missing or nil"))),
    }
}

fn enum_val(lua: &Lua, enum_name: &str, value: u32) -> mlua::Result<Value> {
    match LEnumItem::from_value(enum_name, value) {
        Some(e) => enum_value(lua, e),
        None => Ok(Value::Nil),
    }
}

// ------------------------------------------------------------------ calls

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    let class = match class_of(lua, this) {
        Ok(c) => c,
        Err(e) => return Some(Err(e)),
    };
    let owner = METHODS
        .iter()
        .find(|(m, b)| *m == name && rustudio_core::doc::is_a(&class, b))
        .map(|(_, b)| *b)?;
    Some(call_inner(lua, name, owner, &class, this, args))
}

fn call_inner(lua: &Lua, name: &str, owner: &str, class: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let me = arg(args, 0);
    match (owner, name) {
        // ---------------------------------------------------- Instance
        ("Instance", _) => lcall(lua, name, args.clone()),

        // ---------------------------------------------------- DataModel
        ("DataModel", "GetMessage") => ok(s(lua, "")?),
        ("DataModel", "GetRemoteBuildMode") => ok(Value::Boolean(false)),
        ("DataModel", "IsGearTypeAllowed") => {
            enum_arg(args, 1, "GearType")?;
            ok(Value::Boolean(false))
        }
        ("DataModel", "DefineFastFlag" | "DefineFastInt" | "DefineFastString" | "GetFastFlag" | "GetFastInt" | "GetFastString" | "GetEngineFeature" | "SetFlagVersion" | "GetPlaySessionId")
        | ("ScriptContext", "AddCoreScriptLocal")
        | ("InsertService", "LoadLocalAsset" | "GetLocalFileContents")
        | ("UserInputService", "GetPlatform")
        | ("GuiService", "GetNotificationTypeList")
        | ("StarterGui", "RegisterSetCore" | "RegisterGetCore")
        | ("RunService", "GetRobloxVersion" | "GetCoreScriptVersion" | "SetRobloxGuiFocused" | "GetRobloxGuiFocused")
        | ("MessageBusService" | "MessageBusConnection" | "LocalStorageService"
            | "IXPService" | "MemStorageService" | "MemStorageConnection"
            | "RbxAnalyticsService" | "SessionService" | "ExperienceService"
            | "PolicyService" | "SafetyService" | "PermissionsService"
            | "ThirdPartyUserService" | "NotificationService" | "AdService"
            | "AchievementService" | "Animator" | "CaptureService" | "HttpRequest"
            | "AvatarEditorService" | "GenericChallengeService" | "AvatarChatService"
            | "VideoCaptureService" | "CoreGui" | "EventIngestService" | "SocialService"
            | "GroupService" | "AvatarCreationService" | "MarketplaceService"
            | "PlayerScripts" | "TelemetryService" | "AudioFocusService" | "SoundService"
            | "MaterialService", _) => core_members::call(lua, owner, name, args),
        ("DataModel", "OpenScreenshotsFolder")
        | ("RenderSettings", "GetMaxQualityLevel")
        | ("HttpService", "RequestInternal" | "GetHttpEnabled" | "SetHttpEnabled" | "GetUserAgent" | "JSONDecodeAsync" | "JSONEncodeAsync")
        | ("HttpRbxApiService", "GetDocumentationUrl")
        | ("TextService", "GetTextSize" | "GetTextBoundsAsync" | "GetTextSizeOffsetAsync") => {
            core_members::call(lua, owner, name, args)
        }
        ("UserGameSettings", "GetDefaultFramerateCap" | "GetTutorialState" | "ResetOnboardingCompleted" | "SetTutorialState") => {
            core_members::call(lua, owner, name, args)
        }

        // ---------------------------------------------------- RunService
        ("RunService", "BindToSimulation" | "UnbindFromSimulation" | "BindToAnimation") => lcall(lua, name, args.clone()),
        ("RunService", "GetPredictionStatus") => {
            // Nothing is predicted: the server is authoritative over all of
            // its instances; a client predicts nothing either (Studio's edit
            // DataModel answers None).
            let v = if world(lua)?.side == Side::Server { 0 } else { 2 };
            ok(enum_val(lua, "PredictionStatus", v)?)
        }
        ("RunService", "IsResimulating") => ok(Value::Boolean(false)),
        ("RunService", "SetPredictionMode") => {
            if opt_inst(&arg(args, 1)).is_none() {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            enum_arg(args, 2, "PredictionMode")?;
            nothing()
        }

        // ---------------------------------------------------- LogService / Logger
        ("LogService", "GetLogHistory") => {
            capture_output(lua)?;
            let entries = state(lua)?.history.clone();
            let t = lua.create_table_with_capacity(entries.len(), 0)?;
            for (i, (msg, ty, at)) in entries.into_iter().enumerate() {
                let e = lua.create_table()?;
                e.set("message", msg)?;
                e.set("messageType", enum_val(lua, "MessageType", ty)?)?;
                e.set("timestamp", at)?;
                t.set(i + 1, e)?;
            }
            ok(Value::Table(t))
        }
        ("LogService", "ClearOutput") => {
            // Studio clears its Output window; the session's history stays.
            nothing()
        }
        ("LogService", "GetHttpResultHistory") => ok(Value::Table(lua.create_table()?)),
        ("LogService", "RequestHttpResultApproved") => {
            world(lua)?.fire(this, "OnHttpResultApproved", vec![Value::Boolean(true)]);
            nothing()
        }
        ("LogService", "RequestServerOutput" | "RequestServerHttpResult") => nothing(),
        ("LogService", "ExecuteScript") => {
            if let Ok(code) = arg_str(args, 1, "string") {
                if !code.trim().is_empty() {
                    let _ = lua.load(&code).set_name("=DevConsoleCommand").exec();
                }
            }
            nothing()
        }
        ("ClientReplicator", "RequestServerStats") => nothing(),
        ("LogService" | "Logger", "GetLogger") => lcall(lua, "GetLogger", args.clone()),
        ("LogService" | "Logger", "Info" | "Warn" | "Output" | "Log") => {
            let mut a = MultiValue::new();
            a.push_back(me);
            a.push_back(s(lua, name)?);
            a.extend(rest(args));
            lcall(lua, "log", a)
        }

        // ---------------------------------------------------- ScriptContext
        ("ScriptContext", _) => Err(capability("call", name, "PluginOrOpenCloud")),

        // ---------------------------------------------------- Stats
        ("Stats", "GetBrowserTrackerId") => ok(s(lua, "0")?),
        ("Stats", "GetMemoryUsageMbForTag") => {
            let tag = enum_arg(args, 1, "DeveloperMemoryTag")?;
            let lua_mb = lua.used_memory() as f64 / (1024.0 * 1024.0);
            ok(Value::Number(match tag {
                0 => (rss_mb() - lua_mb).max(0.0),
                4 => lua_mb,
                _ => 0.0,
            }))
        }
        ("Stats", "GetTotalMemoryUsageMb") => ok(Value::Number(rss_mb())),
        ("Stats", _) => Err(capability("call", name, "InternalTest")),
        ("StatsItem", "GetValue" | "GetValueString") => {
            let item_name = world(lua)?
                .d()
                .dom
                .get_by_ref(this)
                .map(|i| i.name.clone())
                .unwrap_or_default();
            let ft = state(lua)?.frame_time * 1000.0;
            let val = match item_name.as_str() {
                "Memory" => rss_mb(),
                "CPU" => if ft > 0.0 { ft } else { 16.6 },
                "GPU" => if ft > 0.0 { (ft * 0.6).max(0.5) } else { 8.0 },
                "NetworkSent" | "NetworkReceived" => 0.0,
                "Ping" => 1.0,
                "MaxMemory" => 1024.0,
                "MaxCPU" | "MaxGPU" => 16.67,
                "MaxNetworkSent" | "MaxNetworkReceived" => 50.0,
                "MaxPing" => 100.0,
                _ => 0.0,
            };
            if name == "GetValueString" {
                ok(s(lua, format!("{val:.2}"))?)
            } else {
                ok(Value::Number(val))
            }
        }

        // ---------------------------------------------------- CollectionService
        ("CollectionService", "CreateCollection") => Err(rt_err("Collections are not enabled")),
        ("CollectionService", "GetCollection") => {
            arg_str(args, 1, "string")?;
            ok(Value::Table(lua.create_table()?))
        }
        ("CollectionService", "GetCollections") => {
            if opt_inst(&arg(args, 1)).is_none() {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            ok(Value::Table(lua.create_table()?))
        }

        // ---------------------------------------------------- TweenService
        ("TweenService", "SmoothDamp") => lcall(lua, "SmoothDamp", args.clone()),

        // ---------------------------------------------------- HttpService
        ("HttpService", "GetSecret") => {
            arg_str(args, 1, "string")?;
            Err(rt_err("Can't find secret with given key"))
        }
        ("HttpService", "CreateWebStreamClient") => create_stream(lua, this, args),
        ("WebStreamClient", "Send") => {
            let data = match arg(args, 1) {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                v @ (Value::String(_) | Value::Integer(_) | Value::Number(_)) => match lua.coerce_string(v)? {
                    Some(d) => d.as_bytes().to_vec(),
                    None => return Err(rt_err("Argument 1 missing or nil")),
                },
                v => return Err(rt_err(format!("Unable to cast {} to string", v.type_name()))),
            };
            let (kind, id, st) = {
                let st = state(lua)?;
                let o = st.streams.0.get(&this).ok_or_else(|| rt_err("WebStreamClient is not connected"))?;
                (o.kind, o.id, o.state)
            };
            // (Both wordings are rustudio's: Studio's are not measured.)
            if kind != stream::Kind::WebSocket {
                return Err(rt_err("Send is only supported for WebSocket clients"));
            }
            match id {
                Some(id) if st == 1 && stream::send(id, data) => nothing(),
                _ => Err(rt_err("WebStreamClient is not connected")),
            }
        }
        ("WebStreamClient", "Close") => {
            let mut st = state(lua)?;
            if let Some(o) = st.streams.0.get_mut(&this) {
                match o.id {
                    Some(id) if o.state <= 1 => stream::close(id, o.kind),
                    // Never connected (permission prompt still up): closed now.
                    None if o.state == 0 => {
                        o.waiting = None;
                        o.state = 3;
                        drop(st);
                        world(lua)?.fire(this, "Closed", vec![]);
                    }
                    _ => {}
                }
            }
            nothing()
        }

        // ---------------------------------------------------- EncodingService
        ("EncodingService", _) => encoding_call(lua, name, args),

        // ---------------------------------------------------- ReflectionService
        ("ReflectionService", "GetClass") => ok(reflect::get_class(lua, &arg_str(args, 1, "string")?, &arg(args, 2))?),
        ("ReflectionService", "GetClasses") => ok(reflect::get_classes(lua, &arg(args, 1))?),
        ("ReflectionService", _) => {
            let kind = match name {
                "GetPropertiesOfClass" => "Property",
                "GetMethodsOfClass" => "Function",
                _ => "Event",
            };
            ok(reflect::members_of(lua, &arg_str(args, 1, "string")?, kind, &arg(args, 2))?)
        }

        // ---------------------------------------------------- AnalyticsService
        ("AnalyticsService", "GetDurationLoggerTimestamp") => Err(capability("call", name, "InternalTest")),
        ("AnalyticsService", "FireEvent") => {
            arg_str(args, 1, "string")?;
            nothing()
        }
        ("AnalyticsService", _) => {
            // Every other call takes the player first: Studio logs (doesn't
            // throw) when it isn't one, and sends nothing in a Play test.
            impl_fn(lua, "analytics_player")?.call::<bool>(arg(args, 1))?;
            nothing()
        }

        // ---------------------------------------------------- CustomLog
        ("CustomLog", _) => Err(capability("call", name, "InternalTest")),

        // ---------------------------------------------------- CustomEvent
        ("CustomEvent", "GetAttachedReceivers") => {
            let list = receivers_of(lua, this)?;
            let t = lua.create_table()?;
            for (i, r) in list.into_iter().enumerate() {
                t.set(i + 1, inst_value(lua, r)?)?;
            }
            ok(Value::Table(t))
        }
        ("CustomEvent", "SetValue") => lcall(lua, "custom_event_set", args.clone()),
        ("CustomEventReceiver", "GetCurrentValue") => {
            let src = match world(lua)?.d().prop(this, "Source") {
                Some(Variant::Ref(r)) if !r.is_none() => Some(r),
                _ => None,
            };
            let src = match src {
                Some(r) => inst_value(lua, r)?,
                None => Value::Nil,
            };
            lcall(lua, "custom_event_value", src)
        }

        // ---------------------------------------------------- settings
        ("UserSettings", "IsUserFeatureEnabled") => {
            let f = arg_str(args, 1, "string")?;
            Err(rt_err(format!("Flag {f} does not exist")))
        }
        ("UserSettings", "Reset") => {
            emit(lua, rustudio_core::log::Level::Error, "Insufficient permissions to set ControlMode".into())?;
            Err(capability("set", "camera control mode", "RobloxScript"))
        }
        ("UserGameSettings", "GetCameraYInvertValue") => {
            let inv = matches!(ugs(lua)?.raw_get::<Value>("CameraYInverted")?, Value::Boolean(true));
            ok(Value::Integer(if inv { -1 } else { 1 }))
        }
        ("UserGameSettings", "GetOnboardingCompleted") => {
            arg_str(args, 1, "string")?;
            ok(Value::Boolean(false))
        }
        ("UserGameSettings", "SetOnboardingCompleted") => {
            arg_str(args, 1, "string")?;
            Err(rt_err("Invalid onboarding ID"))
        }
        ("UserGameSettings", "InFullScreen") => {
            let fs = matches!(ugs(lua)?.raw_get::<Value>("Fullscreen")?, Value::Boolean(true));
            ok(Value::Boolean(fs))
        }
        ("UserGameSettings", "InStudioMode") => ok(Value::Boolean(true)),
        ("UserGameSettings", _) => nothing(),
        ("GlobalSettings", _) => {
            let f = arg_str(args, 1, "string")?;
            if crate::runtime::security::current(lua) >= crate::runtime::security::CORE {
                return core_members::get_global_flag(lua, name, &f);
            }
            Err(rt_err(format!("Flag {f} does not exist")))
        }

        ("Object", "IsA") => {
            let c = arg_str(args, 1, "string")?;
            ok(Value::Boolean(rustudio_core::doc::is_a(class, &c)))
        }

        // ---------------------------------------------------- the rest
        ("ScriptService", "ResolveModulePath") => Err(rt_err("ScriptService:ResolveModulePath is not enabled")),
        ("UniqueIdLookupService", _) => Err(capability("call", name, "RemoteCommand")),
        // rustudio has no MicroProfiler: no captured data to hand out.
        ("MicroProfilerService", "GetDataSize") => ok(Value::Integer(0)),
        ("MicroProfilerService", _) => ok(Value::Integer(0)),
        ("RomarkService", _) => nothing(),
        ("GeneratedFolder", "SetPrimaryPart") => {
            let p = arg(args, 1);
            match opt_inst(&p) {
                Some(r) if rustudio_core::doc::is_a(&class_of(lua, r)?, "BasePart") => {
                    world(lua)?.dm().dom.get_by_ref_mut(this).map(|i| {
                        i.properties.insert("PrimaryPart".into(), Variant::Ref(r));
                    });
                    nothing()
                }
                _ => Err(rt_err("Argument 1 missing or nil")),
            }
        }
        ("ExplorerServiceVisibilityService", _) => {
            let r = opt_inst(&arg(args, 1)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
            ok(Value::Boolean(true))
        }
        ("NetworkReplicator", "GetPlayer") => ok(Value::Nil),
        ("NetworkServer", _) => Err(capability("call", name, "RobloxScript")),
        _ => Err(rt_err(format!("{name} is not a valid member of {class}"))),
    }
}

fn encoding_call(lua: &Lua, name: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    let buf = |v: Vec<u8>| -> mlua::Result<MultiValue> { ok(Value::Buffer(lua.create_buffer(v)?)) };
    match name {
        "Base64Encode" => buf(encoding::base64_encode(&buffer_arg(args, 1)?)),
        "Base64Decode" => {
            let b = buffer_arg(args, 1)?;
            buf(encoding::base64_decode(&b).ok_or_else(|| rt_err("Base64Decode: input is not a base64 string"))?)
        }
        "ComputeStringHash" => {
            let data = match arg(args, 1) {
                Value::String(st) => st.as_bytes().to_vec(),
                Value::Integer(n) => n.to_string().into_bytes(),
                Value::Number(n) => lua.create_string(n.to_string())?.as_bytes().to_vec(),
                _ => return Err(rt_err("Argument 1 missing or nil")),
            };
            let alg = enum_arg(args, 2, "HashAlgorithm")?;
            ok(s(lua, encoding::hash(alg, &data).unwrap_or_default())?)
        }
        "ComputeBufferHash" => {
            let data = buffer_arg(args, 1)?;
            let alg = enum_arg(args, 2, "HashAlgorithm")?;
            buf(encoding::hash(alg, &data).unwrap_or_default())
        }
        "CompressBuffer" => {
            let data = buffer_arg(args, 1)?;
            enum_arg(args, 2, "CompressionAlgorithm")?;
            let level = match arg(args, 3) {
                Value::Nil => 1,
                Value::Integer(n) => n as i32,
                Value::Number(n) => n.trunc() as i32,
                _ => return Err(rt_err("Unable to cast to int")),
            };
            buf(encoding::compress(&data, level).map_err(rt_err)?)
        }
        "DecompressBuffer" => {
            let data = buffer_arg(args, 1)?;
            enum_arg(args, 2, "CompressionAlgorithm")?;
            buf(encoding::decompress(&data).map_err(rt_err)?)
        }
        "GetDecompressedBufferSize" => {
            let data = buffer_arg(args, 1)?;
            enum_arg(args, 2, "CompressionAlgorithm")?;
            ok(match encoding::decompressed_size(&data) {
                Some(n) => Value::Number(n as f64),
                None => Value::Nil,
            })
        }
        _ => Err(rt_err(format!("{name} is not a valid member of EncodingService"))),
    }
}

fn receivers_of(lua: &Lua, ev: Ref) -> mlua::Result<Vec<Ref>> {
    let list = state(lua)?.receivers.get(&ev).cloned().unwrap_or_default();
    let w = world(lua)?;
    let d = w.d();
    // Receivers saved in the place link up without a script setting Source.
    let mut out: Vec<Ref> = list.into_iter().filter(|r| d.dom.get_by_ref(*r).is_some()).collect();
    for i in d.dom.descendants_of(d.dom.root_ref()) {
        if i.class == "CustomEventReceiver"
            && matches!(i.properties.get(&"Source".into()), Some(Variant::Ref(r)) if *r == ev)
            && !out.contains(&i.referent())
        {
            out.push(i.referent());
        }
    }
    Ok(out)
}

fn rss_mb() -> f64 {
    rustudio_core::platform::resident_bytes().unwrap_or(0) as f64 / (1024.0 * 1024.0)
}

// ------------------------------------------------------------------ output

/// A line in the session output, as rustudio's own engine lines are pushed.
fn emit(lua: &Lua, level: rustudio_core::log::Level, text: String) -> mlua::Result<()> {
    world(lua)?.output.push((level, text));
    Ok(())
}

/// Turns output lines the session hasn't seen into log history and
/// LogService.MessageOut (fired deferred, as Studio does).
fn capture_output(lua: &Lua) -> mlua::Result<()> {
    let Some(st) = lua.app_data_ref::<State>() else { return Ok(()) };
    let seen = st.seen;
    drop(st);
    let (fresh, log_service) = {
        let Some(w) = lua.app_data_ref::<World>() else { return Ok(()) };
        if w.output.len() <= seen {
            return Ok(());
        }
        let fresh: Vec<(rustudio_core::log::Level, String)> = w.output[seen..].to_vec();
        let ls = w
            .doc
            .as_ref()
            .and_then(|d| d.find_child(d.dom.root_ref(), "LogService"))
            .filter(|ls| w.listening.contains(ls));
        (fresh, ls)
    };
    let now = (rustudio_core::sim_clock::epoch_secs() * 1000.0).floor() / 1000.0;
    let mut lines = Vec::with_capacity(fresh.len());
    for (level, text) in &fresh {
        let mark = STACK_MARK;
        let (t, info) = match text.strip_prefix(mark) {
            Some(r) => (r, true),
            None => (text.as_str(), false),
        };
        let msg = t.rsplit_once("  —  ").map(|(m, _)| m).unwrap_or(t).to_string();
        let ty = match level {
            rustudio_core::log::Level::Error => 3,
            rustudio_core::log::Level::Warn => 2,
            rustudio_core::log::Level::Info if info => 1,
            rustudio_core::log::Level::Info => 0,
        };
        lines.push((msg, ty, now));
    }
    {
        let mut st = state(lua)?;
        st.seen += fresh.len();
        st.history.extend(lines.iter().cloned());
        // A long session keeps its most recent lines.
        if st.history.len() > 40_000 {
            st.history.drain(..10_000);
        }
    }
    if let Some(ls) = log_service {
        for (msg, ty, _) in lines {
            let args = vec![
                Value::String(lua.create_string(&msg)?),
                enum_val(lua, "MessageType", ty)?,
                Value::Table(lua.create_table()?),
            ];
            world(lua)?.fire(ls, "MessageOut", args);
        }
    }
    Ok(())
}

/// The runtime entered a World: output already in it was seen (or drained).
pub fn on_enter(lua: &Lua) {
    let len = lua.app_data_ref::<World>().map(|w| w.output.len()).unwrap_or(0);
    if let Some(mut st) = lua.app_data_mut::<State>() {
        st.seen = len;
    }
}

/// The runtime is about to hand its World back (and its output drained).
pub fn on_leave(lua: &Lua) {
    let _ = capture_output(lua);
    if let Some(mut st) = lua.app_data_mut::<State>() {
        if let Some(t) = st.step_started.take() {
            st.heartbeat_time = t.elapsed().as_secs_f64();
        }
    }
}

// ------------------------------------------------------------------ HTTP

fn http_enabled_check(lua: &Lua, hs: Ref) -> mlua::Result<()> {
    let on = matches!(world(lua)?.d().prop(hs, "HttpEnabled"), Some(Variant::Bool(true)));
    // Plugins reach the web with HttpEnabled off (measured in Studio: a local
    // plugin's GetAsync / RequestAsync worked, no prompt).
    if on
        || matches!(
            crate::runtime::security::current(lua),
            crate::runtime::security::PLUGIN_IDENT | crate::runtime::security::BUILTIN_PLUGIN
        )
    {
        return Ok(());
    }
    let first = {
        let mut st = state(lua)?;
        !std::mem::replace(&mut st.http_hint_shown, true)
    };
    if first {
        let mark = STACK_MARK;
        emit(lua, rustudio_core::log::Level::Info, format!("{mark}Go to Experience Settings and turn on Allow HTTP requests."))?;
    }
    Err(rt_err("HTTP requests are not enabled. Enable via Experience Settings"))
}

/// `__svc_http_start(hs, method, url, headers, body)` → request id.
/// `start(...)` → id; nil, message on an error; nil, nil while a plugin's
/// HTTP permission prompt is unanswered (the Luau side waits and asks again,
/// as Studio's request waits for the prompt).
fn http_start(lua: &Lua, a: (LInst, String, Value, Option<Table>, Option<mlua::LuaString>)) -> mlua::Result<(Option<u64>, Option<String>)> {
    match http_start_inner(lua, a) {
        Ok(id) => Ok((Some(id), None)),
        Err(e) if super::is_pending(&e) => Ok((None, None)),
        Err(e) => Ok((None, Some(error_message(&e)))),
    }
}

fn http_start_inner(lua: &Lua, (hs, method, url, headers, body): (LInst, String, Value, Option<Table>, Option<mlua::LuaString>)) -> mlua::Result<u64> {
    // Checked in this order, before HttpEnabled (the real signed-in Studio
    // 0.746 with HttpEnabled off still gives these).
    let url = match url {
        Value::String(s) => s.to_str()?.to_string(),
        _ => return Err(rt_err("Invalid URL type, URL should be a string or secret.")),
    };
    let mut hv = Vec::new();
    if let Some(h) = headers {
        for p in h.pairs::<String, Value>() {
            let (k, v) = p?;
            if http::restricted_header(&k) {
                return Err(rt_err(format!("Header \"{k}\" is not allowed!")));
            }
            let v = match v {
                Value::String(s) => s.to_str()?.to_string(),
                _ => return Err(rt_err(format!("Header {k} must have its value be a string or secret!"))),
            };
            hv.push((k, v));
        }
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(rt_err("URL must be http"));
    }
    http_enabled_check(lua, hs.0)?;
    if http::is_blocked_roblox_url(&url) {
        return Err(rt_err("HttpService is not allowed to access that Roblox resource"));
    }
    // A plugin's request asks the store's permission check (the plugin
    // domain, when registered).
    super::check_http(lua, &url)?;
    // Methods are case-sensitive ("get" fails the same way).
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "TRACE") {
        return Err(rt_err("HttpError: Aborted"));
    }
    let place_id = match {
        let w = world(lua)?;
        let d = w.d();
        d.prop(d.dom.root_ref(), "PlaceId")
    } {
        Some(Variant::Int64(n)) => n,
        Some(Variant::Int32(n)) => n as i64,
        _ => 0,
    };
    Ok(http::start(http::Request {
        method,
        url,
        headers: http::studio_headers(hv, place_id),
        body: body.map(|b| b.as_bytes().to_vec()),
    }))
}

/// `__svc_http_internal_start(method, url, headers, body)` → request id (CoreScript / built-in plugin only).
fn http_internal_start(
    lua: &Lua,
    (method, url, headers, body): (Value, Value, Value, Value),
) -> mlua::Result<(Option<u64>, Option<String>)> {
    if !matches!(security::current(lua), security::CORE | security::BUILTIN_PLUGIN) {
        return Ok((None, Some("HttpService.RequestInternal requires RobloxScriptSecurity".into())));
    }
    let url = match url {
        Value::String(s) => s.to_str()?.to_string(),
        _ => return Ok((None, Some("Invalid URL".into()))),
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Ok((None, Some("URL must be http".into())));
    }
    let method = match method {
        Value::String(s) => s.to_str()?.to_ascii_uppercase(),
        _ => "GET".to_string(),
    };
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS") {
        return Ok((None, Some("HttpError: Aborted".into())));
    }
    let mut hv = Vec::new();
    if let Value::Table(h) = headers {
        for p in h.pairs::<String, Value>() {
            if let Ok((k, Value::String(v))) = p {
                if let Ok(vs) = v.to_str() {
                    hv.push((k, vs.to_string()));
                }
            }
        }
    }
    let body_bytes = match body {
        Value::String(b) => Some(b.as_bytes().to_vec()),
        _ => None,
    };
    let id = http::start_internal(http::Request {
        method,
        url,
        headers: hv,
        body: body_bytes,
    });
    Ok((Some(id), None))
}

/// `__svc_http_poll(id)` → nil (pending), or (ok, status, message, headers, body | error).
fn http_poll(lua: &Lua, id: u64) -> mlua::Result<MultiValue> {
    let Some(r) = http::poll(id) else { return Ok(MultiValue::new()) };
    let mut out = MultiValue::new();
    match r {
        Ok(resp) => {
            out.push_back(Value::Boolean(true));
            out.push_back(Value::Integer(resp.status as mlua::Integer));
            out.push_back(s(lua, resp.status_message)?);
            let h = lua.create_table()?;
            for (k, v) in resp.headers {
                h.set(k, v)?;
            }
            out.push_back(Value::Table(h));
            out.push_back(s(lua, resp.body)?);
        }
        Err(e) => {
            out.push_back(Value::Boolean(false));
            out.push_back(s(lua, e)?);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ WebStreamClient

/// Luau's name for a value in "Unable to cast X to Dictionary".
fn cast_name(v: &Value) -> &'static str {
    match v {
        Value::Integer(_) | Value::Number(_) => "double",
        Value::Boolean(_) => "bool",
        Value::String(_) => "string",
        v => v.type_name(),
    }
}

/// The URL a plugin's HTTP permission is asked for (ws → http, the same host).
fn permission_url(url: &str) -> String {
    if let Some(r) = url.strip_prefix("ws://") {
        format!("http://{r}")
    } else if let Some(r) = url.strip_prefix("wss://") {
        format!("https://{r}")
    } else {
        url.to_string()
    }
}

fn place_id(lua: &Lua) -> mlua::Result<i64> {
    let w = world(lua)?;
    let d = w.d();
    Ok(match d.prop(d.dom.root_ref(), "PlaceId") {
        Some(Variant::Int64(n)) => n,
        Some(Variant::Int32(n)) => n as i64,
        _ => 0,
    })
}

/// HttpService:CreateWebStreamClient(type, {Url, Method, Headers, Body}):
/// the client object at once (ConnectionState Connecting); the connection
/// opens on its own thread and Opened / MessageReceived / Error / Closed fire
/// from `step`. The request options are checked with RequestAsync's
/// wording (measured for RequestAsync in services_http.rs; reusing it here
/// is an analogy, not a measurement of this API), then HttpEnabled (plugins
/// skip it: F49, measured for RequestAsync), Roblox's domains, and a
/// plugin's HTTP permission (its prompt may still be up: the client stays
/// Connecting until it is answered). What is and isn't Studio-backed:
/// services_stream.rs's header.
fn create_stream(lua: &Lua, hs: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    use super::Decision;
    let kind = stream::Kind::from_value(enum_arg(args, 1, "WebStreamClientType")?);
    let opts = match arg(args, 2) {
        Value::Table(t) => t,
        Value::Nil => return Err(rt_err("Argument 2 missing or nil")),
        v => return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_name(&v)))),
    };
    let url = match opts.get::<Value>("Url")? {
        Value::String(u) => u.to_str()?.to_string(),
        Value::Nil => return Err(rt_err("Invalid request options")),
        _ => return Err(rt_err("Invalid URL type, URL should be a string or secret.")),
    };
    let method = match opts.get::<Value>("Method")? {
        Value::Nil => "GET".to_string(),
        v => lua.coerce_string(v)?.map(|m| m.to_string_lossy()).unwrap_or_default(),
    };
    let mut hv = Vec::new();
    match opts.get::<Value>("Headers")? {
        Value::Nil => {}
        Value::Table(h) => {
            for p in h.pairs::<String, Value>() {
                let (k, v) = p?;
                if http::restricted_header(&k) {
                    return Err(rt_err(format!("Header \"{k}\" is not allowed!")));
                }
                let v = match v {
                    Value::String(v) => v.to_str()?.to_string(),
                    _ => return Err(rt_err(format!("Header {k} must have its value be a string or secret!"))),
                };
                hv.push((k, v));
            }
        }
        _ => return Err(rt_err("Invalid request options")),
    }
    let body = match opts.get::<Value>("Body")? {
        Value::Nil => None,
        Value::String(b) => Some(b.as_bytes().to_vec()),
        _ => return Err(rt_err("Invalid request options, Body should be a string")),
    };
    if body.is_some() && (method == "GET" || method == "HEAD") && kind != stream::Kind::WebSocket {
        return Err(rt_err("Invalid request options, Body should be empty for 'GET' or 'HEAD' method"));
    }
    let schemes: &[&str] = match kind {
        stream::Kind::WebSocket => &["ws://", "wss://", "http://", "https://"],
        _ => &["http://", "https://"],
    };
    if !schemes.iter().any(|p| url.starts_with(p)) {
        return Err(rt_err("URL must be http"));
    }
    http_enabled_check(lua, hs)?;
    let purl = permission_url(&url);
    if http::is_blocked_roblox_url(&purl) {
        return Err(rt_err("HttpService is not allowed to access that Roblox resource"));
    }
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "TRACE") {
        return Err(rt_err("HttpError: Aborted"));
    }
    let plugin = super::running_plugin(lua);
    let decision = plugin.as_ref().and_then(|p| super::http_decision(p, &purl));
    if let Some(Decision::Deny(m)) = &decision {
        return Err(rt_err(m.clone()));
    }
    let req = stream::Request { kind, method, url, headers: http::studio_headers(hv, place_id(lua)?), body };
    let r = ext::create_any(lua, "WebStreamClient")?;
    if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
        i.name = "WebStreamClient".to_string();
    }
    let owner = crate::runtime::running_script(lua);
    let mut o = StreamObj { kind, id: None, state: 0, owner, waiting: None };
    match (decision, plugin) {
        (Some(Decision::Pending), Some(p)) => o.waiting = Some((p, req)),
        _ => o.id = Some(stream::start(req, lua.app_data_ref::<egui::Context>().as_deref().cloned())),
    }
    state(lua)?.streams.0.insert(r, o);
    ok(inst_value(lua, r)?)
}

/// Once a frame: each client's new connection events become its signals.
fn pump_streams(lua: &Lua) -> mlua::Result<()> {
    use super::Decision;
    let refs: Vec<Ref> = state(lua)?.streams.0.keys().copied().collect();
    if refs.is_empty() {
        return Ok(());
    }
    // A client nothing holds any more (collected): its connection ends.
    let dead: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        refs.iter().filter(|r| d.dom.get_by_ref(**r).is_none()).copied().collect()
    };
    let mut fires: Vec<(Ref, &'static str, Vec<Value>)> = Vec::new();
    {
        let mut st = state(lua)?;
        for r in dead {
            if let Some(o) = st.streams.0.remove(&r) {
                if let Some(id) = o.id {
                    stream::forget(id);
                }
            }
        }
        for (r, o) in st.streams.0.iter_mut() {
            let answer = o.waiting.as_ref().map(|(plugin, req)| super::http_decision(plugin, &permission_url(&req.url)));
            match answer {
                None | Some(Some(Decision::Pending)) => {}
                Some(Some(Decision::Deny(m))) => {
                    o.waiting = None;
                    o.state = 2;
                    fires.push((*r, "Error", vec![Value::Integer(0), s(lua, m)?]));
                }
                Some(_) => {
                    if let Some((_, req)) = o.waiting.take() {
                        o.id = Some(stream::start(req, lua.app_data_ref::<egui::Context>().as_deref().cloned()));
                    }
                }
            }
            let Some(id) = o.id else { continue };
            let mut ended = false;
            for ev in stream::poll(id) {
                match ev {
                    stream::Event::Opened(code, headers) => {
                        o.state = 1;
                        fires.push((*r, "Opened", vec![Value::Integer(code as mlua::Integer), s(lua, headers)?]));
                    }
                    stream::Event::Message(m) => fires.push((*r, "MessageReceived", vec![s(lua, m)?])),
                    stream::Event::Error(code, m) => {
                        o.state = 2;
                        ended = true;
                        fires.push((*r, "Error", vec![Value::Integer(code as mlua::Integer), s(lua, m)?]));
                    }
                    stream::Event::Closed => {
                        o.state = 3;
                        ended = true;
                        fires.push((*r, "Closed", vec![]));
                    }
                }
            }
            if ended {
                stream::forget(id);
                o.id = None;
            }
        }
    }
    let mut w = world(lua)?;
    for (r, name, args) in fires {
        w.fire(r, name, args);
    }
    Ok(())
}

/// A plugin unloads: the clients its scripts made close (no events: none
/// of its code runs after Unloading).
pub fn close_streams_of(lua: &Lua, code: &HashSet<Ref>) {
    let Ok(mut st) = state(lua) else { return };
    for o in st.streams.0.values_mut() {
        if o.owner.is_some_and(|s| code.contains(&s)) {
            if let Some(id) = o.id.take() {
                stream::forget(id);
            }
            o.waiting = None;
            o.state = 3;
        }
    }
}

const HTTP_LUA: &str = r#"
local start, poll, internal_start = ...
local M = __rs_lua_methods
local function fail(m) error(m, 0) end
local function wait_for(id)
	while true do
		local r = table.pack(poll(id))
		if r.n > 0 then return table.unpack(r, 1, r.n) end
		task.wait()
	end
end
local function content_type(ct)
	local names = { [0] = "application/json", "application/xml", "application/x-www-form-urlencoded", "text/plain", "text/xml" }
	if ct == nil then return "application/json" end
	local v = if typeof(ct) == "EnumItem" then ct.Value else tonumber(ct)
	return names[v] or "application/json"
end
local function cast_name(v) return if type(v) == "number" then "double" elseif type(v) == "boolean" then "bool" else typeof(v) end
-- "HTTP 404 (Not Found)" over HTTP/1.1; HTTP/2 has no reason phrase: "HTTP 404".
local function status_error(status, msg)
	if msg == "" then return "HTTP " .. status end
	return "HTTP " .. status .. " (" .. msg .. ")"
end
-- (nil, nil: a plugin's permission prompt is up; ask again each frame.)
local function begin(self, method, url, h, body)
	while true do
		local id, err = start(self, method, url, h, body)
		if id or err then return id, err end
		task.wait()
	end
end
local function simple(self, method, url, body, ct, compress, headers)
	if headers ~= nil and type(headers) ~= "table" then fail("Unable to cast " .. cast_name(headers) .. " to Dictionary") end
	local h = {}
	if headers then for k, v in headers do h[k] = v end end
	if method == "POST" and h["Content-Type"] == nil then h["Content-Type"] = content_type(ct) end
	local id, err = begin(self, method, url, h, body)
	if not id then fail(err) end
	local okk, status, msg, _, resp = wait_for(id)
	if not okk then fail(status) end
	if status < 200 or status >= 300 then fail(status_error(status, msg)) end
	return resp
end
local function rbx_api_url(path)
	if type(path) ~= "string" then fail("Invalid URL") end
	if path:sub(1, 7) == "http://" or path:sub(1, 8) == "https://" then return path end
	if path:sub(1, 1) == "/" then path = path:sub(2) end
	return "https://api.roblox.com/" .. path
end
local function rbx_api_req(method, url, body, ct, headers)
	local h = {}
	if type(headers) == "table" then for k, v in headers do h[k] = v end end
	if (method == "POST" or method == "PUT" or method == "PATCH") and h["Content-Type"] == nil then
		h["Content-Type"] = content_type(ct)
	end
	local id, err = internal_start(method, url, h, body)
	if not id then fail(err or "HttpError: ConnectFail") end
	local okk, status, msg, _, resp = wait_for(id)
	if not okk then fail(status) end
	if status < 200 or status >= 300 then fail(status_error(status, msg)) end
	return resp
end
local prev_get, prev_post, prev_req = M.GetAsync, M.PostAsync, M.RequestAsync
M.GetAsync = function(self, url, nocache, headers)
	if typeof(self) == "Instance" and self.ClassName == "HttpRbxApiService" then
		return rbx_api_req("GET", rbx_api_url(url), nil, nil, nil)
	end
	if typeof(self) ~= "Instance" or self.ClassName ~= "HttpService" then return prev_get(self, url, nocache, headers) end
	return simple(self, "GET", url, nil, nil, nil, headers)
end
M.GetAsyncFullUrl = function(self, url)
	return rbx_api_req("GET", tostring(url), nil, nil, nil)
end
M.PostAsync = function(self, url, data, ct, compress, headers)
	if typeof(self) == "Instance" and self.ClassName == "HttpRbxApiService" then
		-- HttpRbxApiService:PostAsync(apiUrlPath, data, priority, content_type, httpRequestType)
		return rbx_api_req("POST", rbx_api_url(url), tostring(data or ""), compress, nil)
	end
	if typeof(self) ~= "Instance" or self.ClassName ~= "HttpService" then return prev_post(self, url, data, ct, compress, headers) end
	if data == nil then fail("Argument 2 missing or nil") end
	-- (compress: Studio sends the body as it is, verified with httpbin.)
	return simple(self, "POST", url, tostring(data), ct, compress, headers)
end
M.PostAsyncFullUrl = function(self, url, data, priority, ct)
	return rbx_api_req("POST", tostring(url), tostring(data or ""), ct, nil)
end
M.RequestAsync = function(self, opts, priority, ct)
	if typeof(self) == "Instance" and self.ClassName == "HttpRbxApiService" then
		if type(opts) ~= "table" or type(opts.Url) ~= "string" then fail("Invalid request options") end
		local method = if opts.Method == nil then "GET" else tostring(opts.Method)
		return rbx_api_req(method, opts.Url, opts.Body, ct, opts.Headers)
	end
	if typeof(self) ~= "Instance" or self.ClassName ~= "HttpService" then return prev_req(self, opts) end
	if type(opts) ~= "table" then fail("Unable to cast " .. cast_name(opts) .. " to Dictionary") end
	if opts.Url == nil then fail("Invalid request options") end
	local method = if opts.Method == nil then "GET" else tostring(opts.Method)
	if opts.Body ~= nil and type(opts.Body) ~= "string" then fail("Invalid request options, Body should be a string") end
	if opts.Body ~= nil and (method == "GET" or method == "HEAD") then
		fail("Invalid request options, Body should be empty for 'GET' or 'HEAD' method")
	end
	local h = {}
	if opts.Headers then for k, v in opts.Headers do h[k] = v end end
	local id, err = begin(self, method, opts.Url, h, opts.Body)
	if not id then fail(err) end
	local okk, status, msg, headers, body = wait_for(id)
	if not okk then fail(status) end
	return { Success = status >= 200 and status < 300, StatusCode = status, StatusMessage = msg, Headers = headers, Body = body }
end
"#;

// ------------------------------------------------------------------ properties

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let is = |b: &str| rustudio_core::doc::is_a(class, b);
    Ok(Some(match key {
        "Sandboxed" => Value::Boolean(matches!(world(lua)?.d().prop(r, "Sandboxed"), Some(Variant::Bool(true)))),
        // Not scriptable: Studio has no such member for scripts.
        "IsInSandbox" | "PredictionMode" if is("Instance") => {
            let full = world(lua)?.full_name(r);
            return Err(rt_err(format!("{key} is not a valid member of {class} \"{full}\"")));
        }
        // File-backed Studio sessions have no deployed server region.
        "ServerRegion" if class == "DataModel" => s(lua, "Local")?,
        "GearGenreSetting" if class == "DataModel" => enum_val(lua, "GearGenreSetting", 0)?,
        "ClientGitHash" if class == "RunService" => s(lua, "000000")?,
        "ClientFeatures" | "ServerFeatures" if class == "AvatarChatService" => Value::Integer(0),
        "ClientFeaturesInitialized" if class == "AvatarChatService" => Value::Boolean(true),
        "Active" if class == "VideoCaptureService" => Value::Boolean(false),
        "CameraID" if class == "VideoCaptureService" => s(lua, "")?,
        "VideoCaptureEnabled" if class == "GameSettings" => Value::Boolean(false),
        "Version" if class == "CoreGui" => Value::Integer(2),
        "FrameNumber" if class == "RunService" => return Err(capability("read", key, "InternalTest")),
        // Plugins and the command bar read it (measured in Studio: Stopped in
        // the edit DataModel, Running in Play / Run).
        "RunState" if class == "RunService" => {
            if crate::runtime::security::current(lua) == crate::runtime::security::GAME {
                return Err(capability("read", key, "PluginOrOpenCloud"));
            }
            let running = world(lua)?.mode != RunMode::Edit;
            match crate::ltypes::LEnumItem::from_name("RunState", if running { "Running" } else { "Stopped" }) {
                Some(item) => crate::ltypes::enum_value(lua, item)?,
                None => Value::Nil,
            }
        }
        "SelectionThickness" if class == "Selection" => Value::Number(0.02f32 as f64),
        "FullPath" if class == "Logger" => {
            let p = state(lua)?.logger_paths.get(&r).cloned();
            s(lua, p.unwrap_or_else(|| world(lua).map(|w| w.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default()).unwrap_or_default()))?
        }
        // UserSettings().GameSettings: its UserGameSettings.
        "GameSettings" if class == "UserSettings" => {
            let c = {
                let w = world(lua)?;
                let d = w.d();
                d.dom.get_by_ref(r).and_then(|i| {
                    i.children().iter().copied().find(|c| d.class_of(*c).is_some_and(|k| k == "UserGameSettings"))
                })
            };
            match c {
                Some(c) => crate::runtime::inst_value(lua, c)?,
                None => Value::Nil,
            }
        }
        // UserSettings():GetService("UserGameSettings"): the values live in
        // library.luau's table, which the engine reads (RotationType, the
        // game menu's sliders).
        _ if class == "UserGameSettings" => match ugs(lua)?.raw_get::<Value>(key)? {
            Value::Nil => return Ok(None),
            v => v,
        },
        // settings().Studio / Physics / Rendering / Network / Diagnostics:
        // the Studio Settings dialog's values (src/studio_settings.rs).
        // settings().Studio.Theme: the StudioTheme object (GetColor) of the
        // chosen theme (src/plugin_host/api_theme.rs).
        "Theme" if class == "Studio" => super::theme_get(lua)?,
        _ if crate::runtime::domains::settings_host::is_item_class(class) => {
            match crate::runtime::domains::settings_host::lua_get(lua, class, key)? {
                Some(v) => v,
                None => return Ok(None),
            }
        }
        "ConnectionState" if class == "WebSocketClient" => enum_val(lua, "WebSocketState", 3)?,
        "ConnectionState" if class == "WebStreamClient" => {
            let v = state(lua)?.streams.0.get(&r).map(|o| o.state).unwrap_or(3);
            enum_val(lua, "WebStreamClientState", v)?
        }
        "SchedulerDutyCycle" | "SchedulerRate" if class == "TaskScheduler" => Value::Number(0.0),
        "ThreadPoolSize" if class == "TaskScheduler" => Value::Integer(
            std::thread::available_parallelism().map(|n| n.get() as mlua::Integer).unwrap_or(1),
        ),
        _ if class == "Stats" => match stats_prop(lua, key)? {
            Some(v) => v,
            None => return Ok(None),
        },
        "IsLuobuServer" | "LuobuWhitelisted" if class == "PolicyService" => {
            match crate::ltypes::LEnumItem::from_name("TriStateBoolean", "False") {
                Some(item) => crate::ltypes::enum_value(lua, item)?,
                None => Value::Boolean(false),
            }
        }
        "IsCaptureModeForReport" if class == "SafetyService" => Value::Boolean(false),
        "HasActiveUser" if class == "ThirdPartyUserService" => Value::Boolean(false),
        "FriendCommunicationRestrictionStatus" | "VoiceChatRestrictionStatus" if class == "ThirdPartyUserService" => {
            match crate::ltypes::LEnumItem::from_name("ChatRestrictionStatus", "NotRestricted") {
                Some(item) => crate::ltypes::enum_value(lua, item)?,
                None => Value::Nil,
            }
        }
        "IsConnected" | "IsLuaChatEnabled" | "IsLuaGameDetailsEnabled" if class == "NotificationService" => {
            Value::Boolean(false)
        }
        "SelectedTheme" if class == "NotificationService" => s(lua, "Dark")?,
        _ => return Ok(None),
    }))
}

/// library.luau's UserGameSettings values (`__rs_user_game_settings`).
fn ugs(lua: &Lua) -> mlua::Result<mlua::Table> {
    lua.named_registry_value("rs_user_game_settings")
}

fn stats_prop(lua: &Lua, key: &str) -> mlua::Result<Option<Value>> {
    let st = |f: fn(&State) -> f64| -> mlua::Result<f64> { Ok(state(lua).map(|s| f(&s)).unwrap_or(0.0)) };
    Ok(Some(match key {
        "InstanceCount" => {
            let w = world(lua)?;
            let d = w.d();
            Value::Integer(d.dom.descendants_of(d.dom.root_ref()).count() as mlua::Integer)
        }
        "PrimitivesCount" | "MovingPrimitivesCount" => {
            let w = world(lua)?;
            let d = w.d();
            let Some(ws) = d.workspace() else { return Ok(Some(Value::Integer(0))) };
            let parts = d.dom.descendants_of(ws).filter(|i| rustudio_core::doc::is_a(&i.class, "BasePart"));
            let n = if key == "PrimitivesCount" {
                parts.count()
            } else {
                parts
                    .filter(|i| w.velocities.get(&i.referent()).is_some_and(|v| v.length_squared() > 1e-6))
                    .count()
            };
            Value::Integer(n as mlua::Integer)
        }
        "ContactsCount" => Value::Integer(perf::contacts(world(lua)?.d().id) as mlua::Integer),
        "MemoryTrackingEnabled" => Value::Boolean(true),
        "FrameTime" => Value::Number(st(|s| s.frame_time)?),
        "HeartbeatTime" => Value::Number(st(|s| s.heartbeat_time)?),
        "HeartbeatTimeMs" => Value::Number(st(|s| s.heartbeat_time)? * 1000.0),
        "PhysicsStepTime" => Value::Number(st(|s| s.physics_step)?),
        "PhysicsStepTimeMs" => Value::Number(st(|s| s.physics_step)? * 1000.0),
        // What crosses between the session's server and client DataModels
        // (replication and remotes), in Roblox wire-size terms (perf).
        "DataReceiveKbps" | "DataSendKbps" | "PhysicsReceiveKbps" | "PhysicsSendKbps" => {
            let server = world(lua)?.side == Side::Server;
            let to_client = matches!((key, server), ("DataSendKbps" | "PhysicsSendKbps", true) | ("DataReceiveKbps" | "PhysicsReceiveKbps", false));
            let physics = key.starts_with("Physics");
            Value::Number(perf::kbps(to_client, physics))
        }
        // The renderer draws the client's view: a server (Run, or Play's
        // server side) has nothing drawn, as in Studio's Run test.
        _ if key.starts_with("Render") || key.ends_with("Count") => {
            if world(lua)?.side != Side::Client {
                return Ok(Some(if key.ends_with("Count") { Value::Integer(0) } else { Value::Number(0.0) }));
            }
            let f = perf::frame();
            match key {
                "RenderCPUFrameTime" => Value::Number(f.cpu_s),
                "RenderGPUFrameTime" => Value::Number(f.gpu_s),
                "SceneDrawcallCount" => Value::Integer(f.n[0] as mlua::Integer),
                "SceneTriangleCount" => Value::Integer(f.n[1] as mlua::Integer),
                "ShadowsDrawcallCount" => Value::Integer(f.n[2] as mlua::Integer),
                "ShadowsTriangleCount" => Value::Integer(f.n[3] as mlua::Integer),
                "UI2DDrawcallCount" => Value::Integer(f.n[4] as mlua::Integer),
                "UI2DTriangleCount" => Value::Integer(f.n[5] as mlua::Integer),
                "UI3DDrawcallCount" => Value::Integer(f.n[6] as mlua::Integer),
                "UI3DTriangleCount" => Value::Integer(f.n[7] as mlua::Integer),
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    }))
}

/// Engine counters Stats reads, fed by the renderer, the GUI passes,
/// physics and replication (one call each; see services.md). The counters
/// themselves are in core (`bench::perf`) so the renderer and physics can
/// reach them; the network ones stay here, where the runtime is.
pub mod perf {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;
    use std::time::Instant;

    use rbx_dom_weak::types::Variant;

    pub use rustudio_core::bench::perf::{
        contacts, draw, end_frame, frame, set_contacts, Frame, SCENE, SHADOW, UI2D, UI3D,
    };

    // --------------------------------------------------------- network

    /// (when, bytes) sent in each direction: [to client data, to client
    /// physics, to server data, to server physics].
    static NET: Mutex<[VecDeque<(Instant, u64)>; 4]> =
        Mutex::new([VecDeque::new(), VecDeque::new(), VecDeque::new(), VecDeque::new()]);
    static NET_TOTAL: AtomicU64 = AtomicU64::new(0);

    pub fn net(to_client: bool, physics: bool, bytes: u64) {
        if bytes == 0 {
            return;
        }
        NET_TOTAL.fetch_add(bytes, Relaxed);
        if rustudio_core::profiler::active() {
            use rustudio_core::profiler::{rate, Cat, Unit};
            let name = match (to_client, physics) {
                (true, false) => "replication to client",
                (true, true) => "physics to client",
                (false, false) => "replication to server",
                (false, true) => "physics to server",
            };
            rate(name, Cat::Network, Unit::BytesPerSec, bytes as f64);
        }
        let i = (!to_client as usize) * 2 + physics as usize;
        if let Ok(mut q) = NET.lock() {
            let now = Instant::now();
            q[i].push_back((now, bytes));
            while q[i].front().is_some_and(|(t, _)| now.duration_since(*t).as_secs_f64() > 1.0) {
                q[i].pop_front();
            }
        }
    }

    /// Kilobits per second over the last second.
    pub fn kbps(to_client: bool, physics: bool) -> f64 {
        let i = (!to_client as usize) * 2 + physics as usize;
        let Ok(q) = NET.lock() else { return 0.0 };
        let now = Instant::now();
        let bytes: u64 = q[i].iter().filter(|(t, _)| now.duration_since(*t).as_secs_f64() <= 1.0).map(|e| e.1).sum();
        bytes as f64 * 8.0 / 1000.0
    }

    /// A property value's size on Roblox's wire (estimated: the value's own
    /// encoding, no compression).
    pub fn value_bytes(v: &Variant) -> u64 {
        match v {
            Variant::Bool(_) => 1,
            Variant::Int32(_) | Variant::Float32(_) | Variant::Ref(_) => 4,
            Variant::Int64(_) | Variant::Float64(_) | Variant::UDim(_) | Variant::Vector2(_) => 8,
            Variant::String(s) => s.len() as u64 + 2,
            Variant::BinaryString(b) => AsRef::<[u8]>::as_ref(b).len() as u64 + 4,
            Variant::Content(c) => c.as_uri().map_or(0, |u| u.len() as u64) + 2,
            Variant::ContentId(c) => c.as_str().len() as u64 + 2,
            Variant::Vector3(_) | Variant::Color3(_) => 12,
            Variant::Color3uint8(_) => 3,
            Variant::BrickColor(_) | Variant::Enum(_) => 2,
            Variant::UDim2(_) | Variant::Rect(_) => 16,
            Variant::CFrame(_) => 13,
            Variant::NumberSequence(s) => s.keypoints.len() as u64 * 12 + 4,
            Variant::ColorSequence(s) => s.keypoints.len() as u64 * 16 + 4,
            Variant::Tags(t) => t.iter().map(|x| x.len() as u64 + 1).sum::<u64>() + 2,
            Variant::Attributes(a) => a.iter().map(|(k, v)| k.len() as u64 + 2 + value_bytes(v)).sum::<u64>() + 4,
            _ => 8,
        }
    }

    fn xfer_bytes(x: &crate::runtime::Xfer) -> u64 {
        use crate::runtime::Xfer as X;
        match x {
            X::Nil => 1,
            X::Bool(_) => 2,
            X::Num(_) => 9,
            X::Str(s) => s.len() as u64 + 3,
            X::Buffer(b) => b.len() as u64 + 5,
            X::Table(t) => 3 + t.iter().map(|(k, v)| xfer_bytes(k) + xfer_bytes(v)).sum::<u64>(),
            X::Inst(_) => 5,
            X::V3(_) => 13,
            X::V2(_) => 9,
            X::CF(_) => 14,
            X::C3(_) => 13,
            X::Brick(_) | X::EnumItem(_) => 5,
            X::UDim(_) => 9,
            X::UDim2(_) => 17,
            X::Rect(_) => 17,
            X::Ray(_) => 25,
            X::Region3(_) => 25,
            X::NumberRange(_) => 9,
            X::NumberSequence(ns) => 3 + ns.keypoints.len() as u64 * 12,
            X::ColorSequence(cs) => 3 + cs.keypoints.len() as u64 * 16,
            X::PhysicalProperties(_) => 21,
            X::DateTime(_) => 9,
            X::Font(f) => f.0.family.len() as u64 + 6,
            X::TweenInfo(_) => 25,
            X::Vector2int16(_) => 5,
            X::Vector3int16(_) => 7,
            X::Axes(_) | X::Faces(_) => 5,
            X::Content(c) => c.0.as_uri().map_or(0, str::len) as u64 + 4,
            X::Region3int16(_) => 13,
            X::NumberSequenceKeypoint(_) => 13,
            X::ColorSequenceKeypoint(_) => 17,
            X::FloatCurveKey(_) => 21,
            X::Enum(e) => e.0.len() as u64 + 4,
        }
    }

    /// Remote calls crossing between the session's DataModels: the remote's
    /// id, the call kind and each argument.
    pub fn remotes(to_client: bool, msgs: &[crate::runtime::RemoteMsg]) {
        let bytes: u64 = msgs.iter().map(|m| 6 + m.args.iter().map(xfer_bytes).sum::<u64>()).sum();
        net(to_client, false, bytes);
    }

    /// One replicated change: instance id + property id + value.
    pub fn prop_bytes(v: &Variant) -> u64 {
        6 + value_bytes(v)
    }
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    match key {
        "ServerRegion" if class == "DataModel" => {
            Err(rt_err("Unable to assign property ServerRegion. Property is read only"))
        }
        "Sandboxed" if rustudio_core::doc::is_a(class, "Instance") => {
            let b = match value {
                Value::Boolean(b) => *b,
                Value::Nil => false,
                v => return Err(rt_err(format!("Unable to assign property Sandboxed. bool expected, got {}", v.type_name()))),
            };
            world(lua)?.dm().dom.get_by_ref_mut(r).map(|i| {
                i.properties.insert("Sandboxed".into(), Variant::Bool(b));
            });
            Ok(true)
        }
        // settings().Studio.Theme = a StudioTheme (GetAvailableThemes'):
        // Changed + ThemeChanged when it changes the theme.
        "Theme" if class == "Studio" => {
            if super::theme_set(lua, value)? {
                let mut w = world(lua)?;
                w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
                w.fire(r, "Changed:Theme", vec![]);
                w.fire(r, "ThemeChanged", vec![]);
                drop(w);
                super::theme_note(lua);
            }
            Ok(true)
        }
        // The Studio Settings store (see prop_get): Changed fires as for any
        // property; the identity check already ran.
        _ if crate::runtime::domains::settings_host::is_item_class(class) => {
            match crate::runtime::domains::settings_host::lua_set(class, key, value)? {
                Some(changed) => {
                    if changed {
                        let mut w = world(lua)?;
                        w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
                        w.fire(r, &format!("Changed:{key}"), vec![]);
                        if class == "Studio" && key == "Theme" {
                            w.fire(r, "ThemeChanged", vec![]);
                            drop(w);
                            super::theme_note(lua);
                        }
                    }
                    Ok(true)
                }
                None => Ok(false),
            }
        }
        // Kept in library.luau's table (see prop_get); the normal write
        // follows (type check, Changed).
        _ if class == "UserGameSettings" => {
            if key == "SavedQualityLevel" {
                crate::runtime::security::check_set_quality(lua)?;
            }
            let t = ugs(lua)?;
            if !t.raw_get::<Value>(key)?.is_nil() {
                let mut a = MultiValue::new();
                a.push_back(Value::Nil);
                a.push_back(value.clone());
                let v = match t.raw_get::<Value>(key)? {
                    Value::UserData(u) => match u.borrow::<crate::ltypes::LEnumItem>().map(|e| e.enum_type.clone()) {
                        Ok(en) => enum_val(lua, &en, enum_arg(&a, 1, &en)?)?,
                        Err(_) => value.clone(),
                    },
                    _ => value.clone(),
                };
                // RobloxScript members (MasterVolume, CameraYInverted…): the
                // reflection database lists them as unscriptable, so the
                // normal write would refuse them as read-only. The identity
                // check already passed; finish the write here.
                let prev = t.raw_get::<Value>(key)?;
                let changed = prev != v;
                let secured = crate::runtime::security::member_write_secured(class, key);
                if secured || matches!(
                    key,
                    "PerformanceStatsVisible" | "Fullscreen" | "ReducedMotion"
                        | "PreferredTransparency" | "PreferredTextSize"
                        | "ComputerCameraMovementMode" | "ComputerMovementMode"
                        | "ControlMode" | "UiNavigationKeyBindEnabled"
                        | "MouseSensitivity" | "MouseSensitivityFirstPerson"
                        | "MouseSensitivityThirdPerson" | "OnScreenProfilerEnabled"
                        | "MicroProfilerWebServerEnabled" | "HapticStrength"
                        | "ChatTranslationEnabled" | "PeoplePageLayout"
                ) {
                    t.raw_set(key, v.clone())?;
                    if changed {
                        sync_ugs_side_effects(lua, r, key, &v)?;
                        persist_ugs_prop(key, &v);
                        let mut w = world(lua)?;
                        w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
                        w.fire(r, &format!("Changed:{key}"), vec![]);
                    }
                    return Ok(true);
                }
                t.raw_set(key, v.clone())?;
                if changed {
                    sync_ugs_side_effects(lua, r, key, &v)?;
                    persist_ugs_prop(key, &v);
                }
            }
            Ok(false)
        }
        "Source" if class == "CustomEventReceiver" => {
            let new = opt_inst(value);
            if new.is_none() && !matches!(value, Value::Nil) {
                return Err(rt_err("Unable to assign property Source. Object expected"));
            }
            let old = match world(lua)?.d().prop(r, "Source") {
                Some(Variant::Ref(o)) if !o.is_none() => Some(o),
                _ => None,
            };
            if old == new {
                return Ok(true);
            }
            world(lua)?.dm().dom.get_by_ref_mut(r).map(|i| {
                i.properties.insert("Source".into(), Variant::Ref(new.unwrap_or_else(Ref::none)));
            });
            {
                let mut st = state(lua)?;
                if let Some(o) = old {
                    if let Some(v) = st.receivers.get_mut(&o) {
                        v.retain(|x| *x != r);
                    }
                }
                if let Some(n) = new {
                    st.receivers.entry(n).or_default().push(r);
                }
            }
            let me = inst_value(lua, r)?;
            if let Some(o) = old {
                let ov = inst_value(lua, o)?;
                let mut w = world(lua)?;
                w.fire(o, "ReceiverDisconnected", vec![me.clone()]);
                w.fire(r, "EventDisconnected", vec![ov]);
            }
            if let Some(n) = new {
                let nv = inst_value(lua, n)?;
                let mut w = world(lua)?;
                w.fire(n, "ReceiverConnected", vec![me.clone()]);
                w.fire(r, "EventConnected", vec![nv]);
            }
            world(lua)?.fire(r, "Changed", vec![Value::String(lua.create_string("Source")?)]);
            Ok(true)
        }
        // Any Lighting property change: LightingChanged(skyboxChanged = false)
        // (Studio: Ambient = … fires it with false), then the normal write.
        _ if class == "Lighting" && !matches!(key, "Name" | "Parent" | "Archivable") => {
            world(lua)?.fire(r, "LightingChanged", vec![Value::Boolean(false)]);
            Ok(false)
        }
        _ => Ok(false),
    }
}

pub fn write_acts(class: &str, key: &str) -> bool {
    matches!((class, key), ("CustomEventReceiver", "Source")) || class == "UserGameSettings"
        || (class == "Lighting" && !matches!(key, "Name" | "Parent" | "Archivable"))
        || crate::runtime::domains::settings_host::is_item_class(class)
        || key == "Sandboxed"
}

// ------------------------------------------------------------------ install / step

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(State::default());
    let rs = lua.create_table()?;
    rs.set(
        "fire_sync",
        lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let r = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire_sync: Instance expected"))?;
            let name: String = match it.next() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(rt_err("fire_sync: event name expected")),
            };
            fire_sync(lua, r, &name, it.collect());
            Ok(())
        })?,
    )?;
    rs.set(
        "fire",
        lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let r = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire: Instance expected"))?;
            let name: String = match it.next() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(rt_err("fire: event name expected")),
            };
            world(lua)?.fire(r, &name, it.collect());
            Ok(())
        })?,
    )?;
    rs.set(
        "output",
        lua.create_function(|lua, (level, text): (String, String)| {
            use rustudio_core::log::Level;
            let mark = STACK_MARK;
            let (lv, t) = match level.as_str() {
                "warn" => (Level::Warn, text),
                "error" => (Level::Error, text),
                "info" => (Level::Info, format!("{mark}{text}")),
                _ => (Level::Info, format!("{text}  —  ")),
            };
            emit(lua, lv, t)
        })?,
    )?;
    rs.set(
        "create_logger",
        lua.create_function(|lua, (name, path): (String, String)| {
            let r = ext::create_any(lua, "Logger")?;
            if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
                i.name = name;
            }
            state(lua)?.logger_paths.insert(r, path);
            inst_value(lua, r)
        })?,
    )?;
    rs.set(
        "member",
        lua.create_function(|_, (class, name): (String, String)| {
            let Some(api) = rustudio_core::api::get() else { return Ok((None, false)) };
            Ok(match api.lookup(&class, &name) {
                Some((_, m)) => (Some(match m.kind {
                    rustudio_core::api::Kind::Property => "Property",
                    rustudio_core::api::Kind::Function => "Function",
                    rustudio_core::api::Kind::Event => "Event",
                    rustudio_core::api::Kind::Callback => "Callback",
                }), m.read_only),
                None => (None, false),
            })
        })?,
    )?;
    rs.set(
        "hook_sim",
        lua.create_function(|lua, ()| {
            state(lua)?.sim_hooked = true;
            Ok(())
        })?,
    )?;
    rs.set(
        "frame_dt",
        lua.create_function(|lua, ()| {
            let ft = state(lua)?.frame_time;
            Ok(if ft > 0.0 { ft.min(1.0 / 15.0) } else { 1.0 / 60.0 })
        })?,
    )?;
    let start = lua.create_function(http_start)?;
    let internal_start = crate::cmeta::wrap(lua, lua.create_function(http_internal_start)?, false)?;
    let poll = crate::cmeta::wrap(lua, lua.create_function(http_poll)?, false)?;
    rs.set("http_internal_start", internal_start.clone())?;
    rs.set("http_poll", poll.clone())?;
    rs.set("http_debug", std::env::var_os("RUSTUDIO_HTTP_DEBUG").is_some())?;
    let m: Table = lua
        .load(include_str!("services.luau"))
        .set_name("=rustudio.services")
        .call(rs.clone())?;
    lua.set_named_registry_value("svc_impl", m)?;
    core_members::install(lua, &rs)?;
    lua.load(HTTP_LUA)
        .set_name("=rustudio.services.http")
        .call::<()>((start, poll, internal_start))?;
    let ser = lua.create_function(serialize)?;
    let deser = lua.create_function(deserialize)?;
    lua.load(SER_LUA).set_name("=rustudio.services.serialization").call::<()>((ser, deser))?;
    hydrate_persisted_ugs(lua)?;
    Ok(())
}

/// Side effects when a UserGameSettings property changes (audio volume,
/// dedicated change signals, and mirrored GuiService accessibility properties).
fn sync_ugs_side_effects(lua: &Lua, r: Ref, key: &str, v: &Value) -> mlua::Result<()> {
    match key {
        "MasterVolume" => {
            if let Value::Number(n) = v {
                crate::audio::set_master_global(*n as f32);
            } else if let Value::Integer(n) = v {
                crate::audio::set_master_global(*n as f32);
            }
        }
        "PerformanceStatsVisible" => {
            let on = matches!(v, Value::Boolean(true));
            world(lua)?.fire(r, "PerformanceStatsVisibleChanged", vec![Value::Boolean(on)]);
        }
        "Fullscreen" => {
            let on = matches!(v, Value::Boolean(true));
            crate::gui::share().fullscreen_req = Some(on);
            world(lua)?.fire(r, "FullscreenChanged", vec![Value::Boolean(on)]);
        }
        "OnScreenProfilerEnabled" => {
            let on = matches!(v, Value::Boolean(true));
            crate::gui::share().microprofiler_req = Some(on);
        }
        "UiNavigationKeyBindEnabled" => {
            let on = matches!(v, Value::Boolean(true));
            crate::gui::share().ui_nav_toggle_disabled = !on;
        }
        "SavedQualityLevel" => {
            let level = match v {
                Value::UserData(u) => u.borrow::<crate::ltypes::LEnumItem>().ok().map(|e| e.value as u8),
                Value::Integer(i) => Some((*i).clamp(0, 10) as u8),
                Value::Number(f) => Some((*f as i64).clamp(0, 10) as u8),
                _ => None,
            };
            if let Some(level) = level {
                crate::gui::share().saved_quality = Some(level.min(10));
            }
        }
        "ReducedMotion" | "PreferredTransparency" | "PreferredTextSize" => {
            let gs_prop = if key == "ReducedMotion" { "ReducedMotionEnabled" } else { key };
            let gs_ref = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(d.dom.root_ref())
                    .and_then(|root| {
                        root.children()
                            .iter()
                            .copied()
                            .find(|c| d.class_of(*c).is_some_and(|k| k == "GuiService"))
                    })
            };
            if let Some(gs) = gs_ref {
                let mut w = world(lua)?;
                w.fire(gs, "Changed", vec![Value::String(lua.create_string(gs_prop)?)]);
                w.fire(gs, &format!("Changed:{gs_prop}"), vec![]);
            }
        }
        _ => {}
    }
    Ok(())
}

static KEEP_UGS_PERSIST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enable disk persistence of UserGameSettings (`user-game-settings.json`) for
/// interactive Play sessions (`Game::keep_game_settings`).
pub fn set_keep_game_settings(on: bool) {
    KEEP_UGS_PERSIST.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn ugs_settings_path() -> Option<std::path::PathBuf> {
    if cfg!(test) || std::env::var_os("RUSTUDIO_DETERMINISTIC").is_some() {
        return None;
    }
    if let Ok(p) = std::env::var("RUSTUDIO_GAME_SETTINGS_FILE") {
        if !p.is_empty() {
            return Some(std::path::PathBuf::from(p));
        }
    }
    if !KEEP_UGS_PERSIST.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os("RUSTUDIO_NO_SETTINGS_SAVE").is_some()
    {
        return None;
    }
    Some(rustudio_core::paths::config().join("rustudio/user-game-settings.json"))
}

/// UserGameSettings the escape menu saves across Play sessions. MasterVolume,
/// MouseSensitivity and CameraYInverted are owned by `game-settings.json`
/// (rustudio_core::game_settings, applied at Play start): writes of those go
/// there (`persist_shared_setting`) so both menus share one store and the
/// value a person last chose is the one the next Play loads.
const PERSISTED_UGS_KEYS: &[&str] = &[
    "ControlMode",
    "ComputerCameraMovementMode",
    "ComputerMovementMode",
    "SavedQualityLevel",
    "PerformanceStatsVisible",
    "ReducedMotion",
    "PreferredTransparency",
    "PreferredTextSize",
    "UiNavigationKeyBindEnabled",
    "ChatTranslationEnabled",
    "PeoplePageLayout",
];

fn persist_shared_setting(key: &str, v: &Value) -> bool {
    let num = match v {
        Value::Number(f) if f.is_finite() => Some(*f),
        Value::Integer(i) => Some(*i as f64),
        _ => None,
    };
    match key {
        "MasterVolume" => {
            if let Some(f) = num {
                rustudio_core::game_settings::update(|s| s.volume = Some(f as f32));
            }
        }
        "MouseSensitivity" => {
            if let Some(f) = num {
                rustudio_core::game_settings::update(|s| s.sensitivity = Some(f));
            }
        }
        "CameraYInverted" => {
            if let Value::Boolean(b) = v {
                rustudio_core::game_settings::update(|s| s.inverted = Some(*b));
            }
        }
        _ => return false,
    }
    true
}

fn persist_ugs_prop(key: &str, v: &Value) {
    if matches!(key, "MasterVolume" | "MouseSensitivity" | "CameraYInverted") {
        if ugs_settings_path().is_some() {
            persist_shared_setting(key, v);
        }
        return;
    }
    if !PERSISTED_UGS_KEYS.contains(&key) {
        return;
    }
    let Some(path) = ugs_settings_path() else { return };
    let json_val = match v {
        Value::Boolean(b) => serde_json::Value::Bool(*b),
        Value::Integer(i) => serde_json::json!(i),
        Value::Number(f) if f.is_finite() => serde_json::json!(f),
        Value::String(s) => match s.to_str() {
            Ok(st) => serde_json::Value::String(st.to_string()),
            Err(_) => return,
        },
        Value::UserData(u) => match u.borrow::<crate::ltypes::LEnumItem>() {
            Ok(e) => serde_json::json!({ "enum": e.enum_type, "value": e.value }),
            Err(_) => return,
        },
        _ => return,
    };
    let mut map = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&s).ok())
        .unwrap_or_default();
    map.insert(key.to_string(), json_val);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(&path, text);
    }
}

fn hydrate_persisted_ugs(lua: &Lua) -> mlua::Result<()> {
    let Some(path) = ugs_settings_path() else { return Ok(()) };
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
    let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text) else {
        return Ok(());
    };
    let Ok(t) = ugs(lua) else { return Ok(()) };
    for (k, val) in map {
        if !PERSISTED_UGS_KEYS.contains(&k.as_str()) {
            continue;
        }
        let lv = match val {
            serde_json::Value::Bool(b) => Value::Boolean(b),
            serde_json::Value::Number(n) => match n.as_f64() {
                Some(f) => Value::Number(f),
                None => continue,
            },
            serde_json::Value::String(s) => Value::String(lua.create_string(s)?),
            serde_json::Value::Object(o) => {
                let Some(en) = o.get("enum").and_then(|v| v.as_str()) else { continue };
                let Some(ev) = o.get("value").and_then(|v| v.as_u64()) else { continue };
                enum_val(lua, en, ev as u32)?
            }
            _ => continue,
        };
        if !matches!(lv, Value::Nil) {
            let _ = t.raw_set(k.as_str(), lv.clone());
            match k.as_str() {
                "MasterVolume" => {
                    if let Value::Number(n) = lv {
                        crate::audio::set_master_global(n as f32);
                    }
                }
                "UiNavigationKeyBindEnabled" => {
                    crate::gui::share().ui_nav_toggle_disabled = !matches!(lv, Value::Boolean(true));
                }
                "SavedQualityLevel" => {
                    let level = match &lv {
                        Value::UserData(u) => u.borrow::<crate::ltypes::LEnumItem>().ok().map(|e| e.value as u8),
                        Value::Integer(i) => Some((*i).clamp(0, 10) as u8),
                        Value::Number(f) => Some((*f as i64).clamp(0, 10) as u8),
                        _ => None,
                    };
                    if let Some(level) = level {
                        crate::gui::share().saved_quality = Some(level.min(10));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Fires `name` on `r` now, each handler in its own thread, as Roblox does
/// for events that fire synchronously (Logger.MessageOut).
fn fire_sync(lua: &Lua, r: Ref, name: &str, args: Vec<Value>) {
    let key = (r, name.to_string());
    let (funcs, waiters) = {
        let Ok(mut s) = signals(lua) else { return };
        let funcs: Vec<(Function, u8)> = s.conns.get(&key).map(|v| v.iter().map(|c| (c.func.clone(), c.ident)).collect()).unwrap_or_default();
        s.remove_connections(&key, false, |c| c.once);
        let waiters: Vec<mlua::Thread> = s.waiters.remove(&key).unwrap_or_default().into_iter().map(|(_, t)| t).collect();
        (funcs, waiters)
    };
    for (f, ident) in funcs {
        match lua.create_thread(f) {
            Ok(th) => {
                crate::runtime::security::set(&th, ident);
                resume(lua, &th, args.clone())
            }
            Err(e) => report(lua, &e),
        }
    }
    for th in waiters {
        resume(lua, &th, args.clone());
    }
}

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    // (RunService.FrameTime: simulated under --fixed-dt)
    let edit = world(lua).is_ok_and(|w| w.mode == RunMode::Edit);
    let now = rustudio_core::sim_clock::now();
    let hooked = {
        let mut st = state(lua)?;
        if let Some(prev) = st.last_step.replace(now) {
            st.frame_time = now.duration_since(prev).as_secs_f64();
        }
        st.step_started = Some(now);
        if !edit {
            // The physics step's own time (play.rs's p3 section), per step.
            let (ms, calls) = rustudio_core::bench::section_total("p3_physics_step");
            let (pms, pcalls) = std::mem::replace(&mut st.physics_prev, (ms, calls));
            if calls > pcalls && ms >= pms {
                st.physics_step = (ms - pms) / (calls - pcalls) as f64 / 1000.0;
            }
        }
        st.sim_hooked
    };
    // BindToSimulation / BindToAnimation run inside the physics step: just
    // before this frame's PostSimulation.
    if hooked {
        let mut w = world(lua)?;
        let rs = w.doc.as_ref().and_then(|d| d.find_child(d.dom.root_ref(), "RunService"));
        if let Some(rs) = rs {
            // The fire sits in `now` (Immediate places) or `events` (Deferred).
            if let Some(i) = w.now.iter().position(|e| e.0 == rs && e.1 == "PostSimulation") {
                let seq = w.now[i].3;
                let args = w.now[i].2.clone();
                w.now.insert(i, (rs, "__svc_sim".to_string(), args, seq));
            } else if let Some(i) = w.events.iter().position(|e| e.0 == rs && e.1 == "PostSimulation") {
                let (seq, depth) = (w.events[i].3, w.events[i].4);
                let args = w.events[i].2.clone();
                w.events.insert(i, (rs, "__svc_sim".to_string(), args, seq, depth));
            }
        }
    }
    tag_and_service_events(lua)?;
    flush_item_changed(lua)?;
    pump_streams(lua)?;
    Ok(())
}

/// CollectionService.TagAdded / TagRemoved and ServiceProvider.ServiceAdded
/// / ServiceRemoving, worked out once a frame from what changed.
fn tag_and_service_events(lua: &Lua) -> mlua::Result<()> {
    let (added, removed, svc_new, svc_gone, root) = {
        let w = world(lua)?;
        let Some(d) = w.doc.as_ref() else { return Ok(()) };
        let root = d.dom.root_ref();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        TAG_FIRES.with(|q| {
            let mut q = q.borrow_mut();
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *q).into_iter().partition(|e| e.0 == root);
            *q = rest;
            for (_, add, t) in mine {
                if add { added.push(t) } else { removed.push(t) }
            }
        });
        let (mut svc_new, mut svc_gone) = (Vec::new(), Vec::new());
        let mut st = state(lua)?;
        let version = (root, d.tree_revision);
        if w.listening.contains(&root) && st.services.as_ref().is_none_or(|(prev, _)| *prev != version) {
            let api = rustudio_core::api::get();
            let now: HashSet<Ref> = d
                .dom
                .get_by_ref(root)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| {
                    d.dom.get_by_ref(*c).is_some_and(|i| api.and_then(|a| a.classes.get(i.class.as_str())).is_some_and(|c| c.service))
                })
                .collect();
            if let Some((_, prev)) = &st.services {
                svc_new = now.difference(prev).copied().collect();
                svc_gone = prev.difference(&now).copied().collect();
            }
            st.services = Some((version, now));
        }
        (added, removed, svc_new, svc_gone, root)
    };
    if !added.is_empty() || !removed.is_empty() {
        let f = impl_fn(lua, "tag_check")?;
        f.call::<()>((lua.create_sequence_from(added)?, lua.create_sequence_from(removed)?))?;
    }
    for s in svc_new {
        let v = inst_value(lua, s)?;
        world(lua)?.fire(root, "ServiceAdded", vec![v]);
    }
    for s in svc_gone {
        let v = inst_value(lua, s)?;
        world(lua)?.fire(root, "ServiceRemoving", vec![v]);
    }
    Ok(())
}

// ------------------------------------------------------------------ ItemChanged

thread_local! {
    /// Property changes waiting to become DataModel.ItemChanged: (instance,
    /// property). Queued by `World::fire` for each Changed while the
    /// DataModel has listeners.
    static ITEM_CHANGED: std::cell::RefCell<Vec<(Ref, Ref, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// CollectionService tag fires ("TagAdded:x" / "TagRemoved:x") this
    /// frame: (DataModel root, added?, tag).
    static TAG_FIRES: std::cell::RefCell<Vec<(Ref, bool, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Called by `World::fire` for every Changed and Tag… fire (even on
/// instances nobody listens to).
pub fn on_fire(w: &World, r: Ref, name: &str, args: &[Value]) {
    let Some(d) = w.doc.as_ref() else { return };
    let root = d.dom.root_ref();
    if name != "Changed" {
        let (added, tag) = match (name.strip_prefix("TagAdded:"), name.strip_prefix("TagRemoved:")) {
            (Some(t), _) => (true, t),
            (_, Some(t)) => (false, t),
            _ => return,
        };
        if !w.listening.contains(&r) {
            return;
        }
        TAG_FIRES.with(|q| {
            let mut q = q.borrow_mut();
            if q.len() > 50_000 {
                q.clear();
            }
            q.push((root, added, tag.to_string()));
        });
        return;
    }
    if !w.item_changed {
        return;
    }
    // A ValueBase's Changed carries the new value: its property is Value.
    let prop = match args.first() {
        Some(Value::String(s)) => s.to_string_lossy(),
        _ => "Value".to_string(),
    };
    ITEM_CHANGED.with(|q| {
        let mut q = q.borrow_mut();
        // A DataModel that stopped stepping (its session ended) never takes its own.
        if q.len() > 50_000 {
            q.clear();
        }
        q.push((root, r, prop));
    });
}

fn flush_item_changed(lua: &Lua) -> mlua::Result<()> {
    let root = world(lua)?.d().dom.root_ref();
    // Server and client share this thread: take only this DataModel's.
    let list: Vec<(Ref, String)> = ITEM_CHANGED.with(|q| {
        let mut q = q.borrow_mut();
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *q).into_iter().partition(|e| e.0 == root);
        *q = rest;
        mine.into_iter().map(|(_, r, p)| (r, p)).collect()
    });
    for (r, prop) in list {
        // Only instances still in the DataModel.
        let inside = {
            let w = world(lua)?;
            let d = w.d();
            let mut cur = Some(r);
            let mut found = false;
            while let Some(c) = cur {
                if c == root {
                    found = true;
                    break;
                }
                cur = d.dom.get_by_ref(c).map(|i| i.parent()).filter(|p| !p.is_none());
            }
            found && r != root
        };
        if !inside {
            continue;
        }
        let v = inst_value(lua, r)?;
        let p = Value::String(lua.create_string(&prop)?);
        world(lua)?.fire(root, "ItemChanged", vec![v, p]);
    }
    // Still connected to (or waited on)? Off again once nothing is: a
    // connect turns it back on at once (runtime.rs rs_connect).
    let on = crate::runtime::hears(lua, root, "ItemChanged");
    world(lua)?.item_changed = on;
    Ok(())
}

// ------------------------------------------------------------------ SerializationService

/// `__svc_serialize({instances})` → buffer: an rbxm (binary model), as
/// Studio's SerializeInstancesAsync writes ("<roblox!" header).
fn serialize(lua: &Lua, list: Table) -> mlua::Result<Value> {
    let mut refs = Vec::new();
    for v in list.sequence_values::<Value>() {
        match opt_inst(&v?) {
            Some(r) => refs.push(r),
            None => return Err(rt_err("Unable to cast value to Objects")),
        }
    }
    if refs.is_empty() {
        return Err(rt_err("No instances provided for serialization"));
    }
    let mut out = Vec::new();
    {
        let w = world(lua)?;
        rbx_binary::to_writer(&mut out, &w.d().dom, &refs).map_err(|e| rt_err(e.to_string()))?;
    }
    Ok(Value::Buffer(lua.create_buffer(out)?))
}

/// `__svc_deserialize(buffer)` → {instances}, parentless copies.
fn deserialize(lua: &Lua, v: Value) -> mlua::Result<Table> {
    let Value::Buffer(b) = v else { return Err(rt_err("Argument 1 missing or nil")) };
    let bytes = b.to_vec();
    let dom = rustudio_core::doc::Document::decode(&bytes).map_err(rt_err)?;
    let roots = dom.root().children().to_vec();
    let made: Vec<Ref> = {
        let mut w = world(lua)?;
        let dest = &mut w.dm().dom;
        roots.iter().map(|r| dom.clone_into_external(*r, dest)).collect()
    };
    let t = lua.create_table()?;
    for (i, r) in made.into_iter().enumerate() {
        t.set(i + 1, inst_value(lua, r)?)?;
    }
    Ok(t)
}

const SER_LUA: &str = r#"
local ser, deser = ...
local M = __rs_lua_methods
local function clean(e) return (string.gsub(string.gsub(tostring(e), "^runtime error: ", ""), "\n.*$", "")) end
local function call(f, ...)
	local ok, r = pcall(f, ...)
	if not ok then error(clean(r), 0) end
	return r
end
M.SerializeInstancesAsync = function(self, list)
	if type(list) ~= "table" then error("Argument 1 missing or nil", 0) end
	local b = call(ser, list)
	task.wait()
	return b
end
M.DeserializeInstancesAsync = function(self, b)
	if typeof(b) ~= "buffer" then error("Argument 1 missing or nil", 0) end
	local r = call(deser, b)
	task.wait()
	return r
end
"#;

#[cfg(test)]
mod offline_data_model_tests {
    use crate::runtime::{RunMode, Runtime, World};
    use rustudio_core::doc::Document;

    #[test]
    fn api_tail_offline_server_region_is_read_only() {
        let runtime = Runtime::new().unwrap();
        runtime.enter(World::new(Document::new_place(), RunMode::Run));
        runtime.bind_globals().unwrap();
        runtime.lua.load(r#"
            assert(game.ServerRegion == "Local")
            local ok, err = pcall(function() game.ServerRegion = "invalid" end)
            assert(not ok and err == "Unable to assign property ServerRegion. Property is read only")
        "#).exec().unwrap();
        runtime.leave();
    }

    #[test]
    fn coreui_settings_and_guistate_side_effects() {
        use crate::runtime::security;
        let runtime = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        runtime.enter(w);
        runtime.bind_globals().unwrap();
        {
            let mut sh = crate::gui::share();
            sh.core_menu_open = false;
            sh.fullscreen_req = None;
            sh.microprofiler_req = None;
            sh.saved_quality = None;
            sh.ui_nav_toggle_disabled = false;
        }
        security::with_main_identity(&runtime.lua, security::CORE, || {
            runtime.lua.load(r#"
                local GS = game:GetService("GuiService")
                local ugs = UserSettings():GetService("UserGameSettings")
                GS:SetMenuIsOpen(true, "SettingsMenu")
                assert(GS.MenuIsOpen == true)
                ugs.Fullscreen = true
                ugs.OnScreenProfilerEnabled = true
                ugs.SavedQualityLevel = Enum.SavedQualitySetting.QualityLevel4
                ugs.UiNavigationKeyBindEnabled = false
                ugs.ReducedMotion = true
                assert(GS.ReducedMotionEnabled == true)

                local btn = Instance.new("TextButton")
                local states = {}
                btn:GetPropertyChangedSignal("GuiState"):Connect(function()
                    table.insert(states, btn.GuiState.Name)
                end)
                btn.Interactable = false
                btn.Interactable = true
                assert(#states == 2 and states[1] == "NonInteractable" and states[2] == "Idle",
                    "expected NonInteractable->Idle, got " .. table.concat(states, ","))
            "#).exec()
        }).unwrap();
        runtime.dispatch();
        {
            let sh = crate::gui::share();
            assert!(sh.core_menu_open);
            assert_eq!(sh.fullscreen_req, Some(true));
            assert_eq!(sh.microprofiler_req, Some(true));
            assert_eq!(sh.saved_quality, Some(4));
            assert!(sh.ui_nav_toggle_disabled);
        }
        security::with_main_identity(&runtime.lua, security::CORE, || {
            runtime.lua.load(r#"
                game:GetService("GuiService"):SetMenuIsOpen(false, "SettingsMenu")
            "#).exec()
        }).unwrap();
        assert!(!crate::gui::share().core_menu_open);
        runtime.leave();
    }

    #[test]
    fn http_service_enabled_and_routing_rules() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let hs = doc
            .find_child(root, "HttpService")
            .unwrap_or_else(|| doc.insert(root, rbx_dom_weak::InstanceBuilder::new("HttpService").with_name("HttpService")));

        // 1. Default HttpEnabled = false blocks GetAsync.
        let runtime = Runtime::new().unwrap();
        runtime.enter(World::new(doc.clone_for_play("Play Off".into()), RunMode::Play));
        runtime.bind_globals().unwrap();
        runtime
            .lua
            .load(
                r#"
                local hs = game:GetService("HttpService")
                assert(hs.HttpEnabled == false, "HttpEnabled should default to false")
                local ok, err = pcall(function()
                    return hs:GetAsync("https://example.com/")
                end)
                assert(not ok and string.find(tostring(err), "HTTP requests are not enabled", 1, true),
                    "expected disabled error, got: " .. tostring(err))
                "#,
            )
            .exec()
            .unwrap();
        runtime.leave();

        // 2. Enabling HttpService.HttpEnabled on the Document persists across clone_for_play
        //    and routes Open Cloud URLs past the Roblox domain block while still blocking
        //    non-Open-Cloud *.roblox.com URLs and path traversal.
        doc.set_props(
            "HttpService.HttpEnabled",
            vec![(hs, rbx_dom_weak::ustr("HttpEnabled"), rbx_dom_weak::types::Variant::Bool(true))],
            None,
        );
        let runtime = Runtime::new().unwrap();
        runtime.enter(World::new(doc.clone_for_play("Play On".into()), RunMode::Play));
        runtime.bind_globals().unwrap();
        runtime
            .lua
            .load(
                r#"
                local hs = game:GetService("HttpService")
                assert(hs.HttpEnabled == true, "HttpEnabled=true must survive clone_for_play")

                local ok_rbx, err_rbx = pcall(function()
                    return hs:RequestAsync({ Url = "https://users.roblox.com/v1/users/1", Method = "BADMETHOD" })
                end)
                assert(not ok_rbx and string.find(tostring(err_rbx), "not allowed to access that Roblox resource", 1, true),
                    "expected Roblox resource block, got: " .. tostring(err_rbx))

                local ok_trav, err_trav = pcall(function()
                    return hs:RequestAsync({ Url = "https://apis.roblox.com/cloud/v2/../secret", Method = "BADMETHOD" })
                end)
                assert(not ok_trav and string.find(tostring(err_trav), "not allowed to access that Roblox resource", 1, true),
                    "expected traversal block, got: " .. tostring(err_trav))

                local ok_oc, err_oc = pcall(function()
                    return hs:RequestAsync({ Url = "https://apis.roblox.com/cloud/v2/users/1", Method = "BADMETHOD" })
                end)
                assert(not ok_oc and string.find(tostring(err_oc), "HttpError: Aborted", 1, true),
                    "Open Cloud URL should pass domain check and reach method validation, got: " .. tostring(err_oc))
                "#,
            )
            .exec()
            .unwrap();
        runtime.leave();
    }

    #[test]
    fn run_service_named_bind_and_unbind_simulation() {
        let doc = Document::new_place();
        let runtime = Runtime::new().unwrap();
        runtime.enter(World::new(doc.clone_for_play("SimBind".into()), RunMode::Play));
        runtime.bind_globals().unwrap();
        runtime
            .lua
            .load(
                r#"
                local RunService = game:GetService("RunService")
                _G.log = {}

                -- Legacy signature: BindToSimulation(fn, freq?, priority?)
                local legacy_conn = RunService:BindToSimulation(function(dt)
                    table.insert(_G.log, "legacy")
                end, Enum.StepFrequency.Hz60, 300)
                assert(legacy_conn and legacy_conn.Connected)

                -- Named signature: BindToSimulation(name, priority, fn)
                local first_conn = RunService:BindToSimulation("HeroSim", 200, function(dt)
                    table.insert(_G.log, "first")
                end)
                assert(first_conn and first_conn.Connected)

                -- Replacing a prior bind with the same name disconnects the old connection
                local second_conn = RunService:BindToSimulation("HeroSim", 100, function(dt)
                    table.insert(_G.log, "second")
                end)
                assert(not first_conn.Connected, "re-binding same name should disconnect prior bind")
                assert(second_conn and second_conn.Connected)
                _G.second_conn = second_conn
                _G.legacy_conn = legacy_conn
                "#,
            )
            .exec()
            .unwrap();

        let rs = {
            let w = runtime.world_mut().unwrap();
            let d = w.d();
            d.find_child(d.dom.root_ref(), "RunService").unwrap()
        };
        runtime.fire(rs, "PostSimulation", vec![mlua::Value::Number(1.0 / 30.0)]);
        runtime.step(1.0 / 30.0);

        runtime
            .lua
            .load(
                r#"
                assert(#_G.log == 2 and _G.log[1] == "second" and _G.log[2] == "legacy",
                    "expected priority-ordered [second, legacy], got: " .. table.concat(_G.log, ","))
                _G.log = {}

                local RunService = game:GetService("RunService")
                RunService:UnbindFromSimulation("HeroSim")
                assert(not _G.second_conn.Connected, "UnbindFromSimulation must disconnect matching bind")
                -- Unbinding a missing name is a safe no-op
                RunService:UnbindFromSimulation("DoesNotExist")
                "#,
            )
            .exec()
            .unwrap();

        runtime.fire(rs, "PostSimulation", vec![mlua::Value::Number(1.0 / 30.0)]);
        runtime.step(1.0 / 30.0);

        runtime
            .lua
            .load(
                r#"
                assert(#_G.log == 1 and _G.log[1] == "legacy",
                    "only legacy bind should run after UnbindFromSimulation, got: " .. table.concat(_G.log, ","))
                _G.legacy_conn:Disconnect()
                "#,
            )
            .exec()
            .unwrap();
        runtime.leave();
    }
}
