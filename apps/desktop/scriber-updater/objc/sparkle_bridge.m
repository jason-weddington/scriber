// Native macOS Sparkle 2 runtime bridge for scriber-updater.
//
// Compiled only on macOS via apps/desktop/scriber-updater/build.rs using Apple
// SDK headers and frameworks only (Foundation, AppKit, Security). No Sparkle
// headers or link-time Sparkle dependency are used: Contents/Frameworks/
// Sparkle.framework is validated inside the main app bundle and loaded via
// NSBundle at runtime.

#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <arpa/inet.h>
#import <netdb.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <stdbool.h>
#import <stdint.h>
#import <stdlib.h>
#import <string.h>

// Pinned ABI version and typed wire codes shared with src/macos.rs.
static const uint32_t SCRIBER_SPARKLE_ABI_VERSION = 1u;

static const uint32_t SCRIBER_CHANNEL_STABLE = 1u;
static const uint32_t SCRIBER_CHANNEL_PREVIEW = 2u;

static const uint32_t SCRIBER_TRIGGER_TIMER = 1u;
static const uint32_t SCRIBER_TRIGGER_WAKE = 2u;
static const uint32_t SCRIBER_TRIGGER_FOREGROUND = 3u;

static const uint32_t SCRIBER_CHECK_ERR_UNREACHABLE_NETWORK = 1u;
static const uint32_t SCRIBER_CHECK_ERR_TLS = 2u;
static const uint32_t SCRIBER_CHECK_ERR_HTTP = 3u;
static const uint32_t SCRIBER_CHECK_ERR_FEED_OR_SIG = 4u;
static const uint32_t SCRIBER_CHECK_ERR_CANCELLED = 5u;
static const uint32_t SCRIBER_CHECK_ERR_OTHER = 6u;

static const uint32_t SCRIBER_PHASE_ERR_DOWNLOAD = 1u;
static const uint32_t SCRIBER_PHASE_ERR_VERIFY = 2u;
static const uint32_t SCRIBER_PHASE_ERR_SWAP = 3u;
static const uint32_t SCRIBER_PHASE_ERR_RELAUNCH = 4u;

static const uint32_t SCRIBER_QUIT_CANCEL_SAFE_NOW = 1u;
static const uint32_t SCRIBER_QUIT_CANCEL_PENDING = 2u;
static const uint32_t SCRIBER_QUIT_CANCEL_FAILED = 3u;

static const uint32_t SCRIBER_QUIT_TERMINATE_NOW = 1u;
static const uint32_t SCRIBER_QUIT_TERMINATE_LATER = 2u;
static const uint32_t SCRIBER_QUIT_TERMINATE_CANCEL = 3u;

static const uint32_t SCRIBER_SAFE_EXIT_ALLOW = 1u;
static const uint32_t SCRIBER_SAFE_EXIT_ABORT = 2u;

// Sparkle 2 SPUUserUpdateChoice values (Sparkle 2.10.1 ABI).
typedef NS_ENUM(NSInteger, ScriberSparkleUserChoice) {
    ScriberSparkleChoiceSkip = 0,
    ScriberSparkleChoiceInstall = 1,
    ScriberSparkleChoiceDismiss = 2,
};

// Sparkle 2 SPUUpdateCheck values.
typedef NS_ENUM(NSInteger, ScriberSparkleUpdateCheck) {
    ScriberSparkleCheckUpdates = 0,
    ScriberSparkleCheckUpdatesInBackground = 1,
    ScriberSparkleCheckUpdateInformation = 2,
};

// Sparkle 2.10.1 SUErrorDomain and SUErrors.h values.
static NSString *const kSparkleErrorDomain = @"SUSparkleErrorDomain";
enum : NSInteger {
    kSUNoPublicDSAFoundError = 1,
    kSUInsufficientSigningError = 2,
    kSUInsecureFeedURLError = 3,
    kSUInvalidFeedURLError = 4,
    kSUAppcastParseError = 1000,
    kSUNoUpdateError = 1001,
    kSUAppcastError = 1002,
    kSURunningFromDiskImageError = 1003,
    kSUResumeAppcastError = 1004,
    kSURunningTranslocated = 1005,
    kSUTemporaryDirectoryError = 2000,
    kSUDownloadError = 2001,
    kSUUnarchivingError = 3000,
    kSUSignatureError = 3001,
    kSUValidationError = 3002,
    kSUFileCopyFailure = 4000,
    kSUAuthenticationFailure = 4001,
    kSUMissingUpdateError = 4002,
    kSUMissingInstallerToolError = 4003,
    kSURelaunchError = 4004,
    kSUInstallationError = 4005,
    kSUDowngradeError = 4006,
    kSUInstallationCanceledError = 4007,
    kSUInstallationAuthorizeLaterError = 4008,
    kSUNotValidUpdateError = 4009,
    kSUAgentInvalidationError = 4010,
    kSUInstallationWriteNoPermissionError = 4012,
};

typedef struct {
    uint32_t abi_version;
    uint32_t configured;
    uint32_t channel;
    uint32_t feed_is_private;
    char *installed_version;
    char *installed_build;
    char *feed_host;
} ScriberSparkleProbeResult;

typedef struct {
    uint32_t abi_version;
    void *ctx;
    void (*on_trigger)(void *ctx, uint32_t trigger);
    void (*on_update_found)(
        void *ctx,
        uint64_t session_id,
        const char *version,
        const char *build,
        const char *release_notes
    );
    void (*on_no_update)(void *ctx, uint64_t session_id);
    void (*on_check_error)(void *ctx, uint64_t session_id, uint32_t err_kind);
    void (*on_download_progress)(
        void *ctx,
        uint64_t session_id,
        uint64_t downloaded,
        uint64_t total,
        bool has_total
    );
    void (*on_verifying)(void *ctx, uint64_t session_id);
    void (*on_ready_to_install)(void *ctx, uint64_t session_id);
    void (*on_install_auth_cancelled)(void *ctx, uint64_t session_id, bool can_retry);
    void (*on_phase_error)(void *ctx, uint64_t session_id, uint32_t phase_err);
    void (*on_quit_cancel_confirmed)(void *ctx, uint64_t session_id);
    void (*on_quit_cancel_failed)(void *ctx, uint64_t session_id);
    void (*on_quit_cancel_timeout)(void *ctx, uint64_t session_id);
    uint32_t (*on_appkit_should_terminate)(void *ctx, bool sparkle_authorized);
} ScriberSparkleCallbacks;

// Lightweight local Obj-C protocol declarations matching Sparkle 2.10.1 selectors
// so we never import Sparkle headers or link Sparkle.framework at build time.
@protocol ScriberSPUAppcastItem <NSObject>
@optional
- (NSString *)displayVersionString;
- (NSString *)versionString;
- (NSString *)itemDescription;
- (NSInteger)signingValidationStatus;
- (BOOL)isInformationOnlyUpdate;
@end

@protocol ScriberSPUUpdater <NSObject>
- (instancetype)initWithHostBundle:(NSBundle *)hostBundle
                 applicationBundle:(NSBundle *)applicationBundle
                        userDriver:(id)userDriver
                          delegate:(id)delegate;
- (BOOL)startUpdater:(NSError **)error;
- (void)setAutomaticallyChecksForUpdates:(BOOL)automaticallyChecksForUpdates;
- (void)setAutomaticallyDownloadsUpdates:(BOOL)automaticallyDownloadsUpdates;
- (void)setSendsSystemProfile:(BOOL)sendsSystemProfile;
- (NSURL *)clearFeedURLFromUserDefaults;
- (void)checkForUpdates;
- (BOOL)canCheckForUpdates;
- (BOOL)sessionInProgress;
@end

// ---- Helpers: strict Info.plist and embedded bundle validation -------------

static void run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

static void run_on_main_async(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_async(dispatch_get_main_queue(), block);
    }
}

static char *dup_nsstring(NSString *value) {
    if (value == nil) {
        return NULL;
    }
    const char *utf8 = [value UTF8String];
    if (utf8 == NULL) {
        return NULL;
    }
    return strdup(utf8);
}

static BOOL is_positive_decimal_string(NSString *value) {
    if (![value isKindOfClass:[NSString class]] || value.length == 0) {
        return NO;
    }
    unichar first = [value characterAtIndex:0];
    if (first < '1' || first > '9') {
        return NO;
    }
    for (NSUInteger i = 1; i < value.length; i++) {
        unichar c = [value characterAtIndex:i];
        if (c < '0' || c > '9') {
            return NO;
        }
    }
    return YES;
}

static BOOL is_valid_ed25519_public_key_base64(NSString *value) {
    if (![value isKindOfClass:[NSString class]] || value.length != 44) {
        return NO;
    }
    if ([value characterAtIndex:43] != '=') {
        return NO;
    }
    for (NSUInteger i = 0; i < 43; i++) {
        unichar c = [value characterAtIndex:i];
        BOOL ok = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
                  (c >= '0' && c <= '9') || c == '+' || c == '/';
        if (!ok) {
            return NO;
        }
    }
    NSData *decoded = [[NSData alloc] initWithBase64EncodedString:value options:0];
    if (decoded == nil || decoded.length != 32) {
        return NO;
    }
    NSString *reencoded = [decoded base64EncodedStringWithOptions:0];
    return [reencoded isEqualToString:value];
}

static NSString *validate_https_feed_host(NSString *raw) {
    if (![raw isKindOfClass:[NSString class]] || raw.length == 0) {
        return nil;
    }
    for (NSUInteger i = 0; i < raw.length; i++) {
        unichar c = [raw characterAtIndex:i];
        if (c <= 0x20 || c == 0x7f) {
            return nil;
        }
    }
    if (![raw hasPrefix:@"https://"] || [raw hasPrefix:@"https:///"]) {
        return nil;
    }
    NSURLComponents *components = [NSURLComponents componentsWithString:raw];
    if (components == nil) {
        return nil;
    }
    if (![[components.scheme lowercaseString] isEqualToString:@"https"]) {
        return nil;
    }
    if (components.user != nil || components.password != nil) {
        return nil;
    }
    NSString *host = components.host;
    if (host == nil || host.length == 0) {
        return nil;
    }
    return host;
}

static BOOL is_private_ipv4_addr(struct in_addr addr) {
    uint32_t ip = ntohl(addr.s_addr);
    // Exclude loopback (127.0.0.0/8).
    if ((ip & 0xff000000u) == 0x7f000000u) {
        return NO;
    }
    // 10.0.0.0/8
    if ((ip & 0xff000000u) == 0x0a000000u) {
        return YES;
    }
    // 172.16.0.0/12
    if ((ip & 0xfff00000u) == 0xac100000u) {
        return YES;
    }
    // 192.168.0.0/16
    if ((ip & 0xffff0000u) == 0xc0a80000u) {
        return YES;
    }
    // 169.254.0.0/16 link-local
    if ((ip & 0xffff0000u) == 0xa9fe0000u) {
        return YES;
    }
    return NO;
}

static BOOL is_private_ipv6_addr(struct in6_addr addr) {
    // Exclude loopback ::1.
    if (IN6_IS_ADDR_LOOPBACK(&addr)) {
        return NO;
    }
    if (IN6_IS_ADDR_V4MAPPED(&addr)) {
        struct in_addr v4;
        memcpy(&v4.s_addr, &addr.s6_addr[12], sizeof(v4.s_addr));
        return is_private_ipv4_addr(v4);
    }
    // ULA fc00::/7
    if ((addr.s6_addr[0] & 0xfe) == 0xfc) {
        return YES;
    }
    // Link-local fe80::/10
    if (addr.s6_addr[0] == 0xfe && (addr.s6_addr[1] & 0xc0) == 0x80) {
        return YES;
    }
    return NO;
}

static BOOL is_private_host(NSString *rawHost) {
    if (rawHost == nil || rawHost.length == 0) {
        return NO;
    }
    NSString *host = [[rawHost lowercaseString] stringByTrimmingCharactersInSet:
        [NSCharacterSet characterSetWithCharactersInString:@"[]"]];
    while ([host hasSuffix:@"."]) {
        host = [host substringToIndex:host.length - 1];
    }
    if (host.length == 0) {
        return NO;
    }
    if ([host isEqualToString:@"localhost"] || [host hasSuffix:@".localhost"]) {
        return NO;
    }
    const char *cstr = [host UTF8String];
    if (cstr == NULL) {
        return NO;
    }
    struct in_addr v4;
    if (inet_pton(AF_INET, cstr, &v4) == 1) {
        return is_private_ipv4_addr(v4);
    }
    struct in6_addr v6;
    if (inet_pton(AF_INET6, cstr, &v6) == 1) {
        return is_private_ipv6_addr(v6);
    }
    if ([host rangeOfString:@"."].location == NSNotFound) {
        return YES;
    }
    NSArray<NSString *> *privateSuffixes = @[
        @".local",
        @".home.arpa",
        @".lan",
        @".home",
        @".internal",
        @".localdomain",
    ];
    for (NSString *suffix in privateSuffixes) {
        if ([host hasSuffix:suffix]) {
            return YES;
        }
    }
    return NO;
}

static BOOL is_plist_bool_true(NSDictionary *info, NSString *key) {
    id val = info[key];
    if (![val isKindOfClass:[NSNumber class]]) {
        return NO;
    }
    return CFGetTypeID((__bridge CFTypeRef)val) == CFBooleanGetTypeID() &&
           [(NSNumber *)val boolValue];
}

static NSBundle *validate_embedded_sparkle_bundle(NSBundle *mainBundle) {
    NSString *appPath = mainBundle.bundlePath;
    if (appPath == nil || ![appPath hasSuffix:@".app"]) {
        return nil;
    }
    NSString *frameworksDir = mainBundle.privateFrameworksPath;
    if (frameworksDir == nil || frameworksDir.length == 0) {
        return nil;
    }
    NSString *canonicalFrameworks = [frameworksDir stringByResolvingSymlinksInPath];
    NSString *expectedFrameworksPrefix =
        [[[appPath stringByResolvingSymlinksInPath]
            stringByAppendingPathComponent:@"Contents/Frameworks"]
            stringByAppendingString:@"/"];
    NSString *sparklePath = [frameworksDir stringByAppendingPathComponent:@"Sparkle.framework"];
    NSFileManager *fm = [NSFileManager defaultManager];

    // Sparkle.framework must be a real directory inside Contents/Frameworks (no symlink escape).
    NSDictionary<NSFileAttributeKey, id> *attrs = [fm attributesOfItemAtPath:sparklePath error:nil];
    if (attrs == nil || ![attrs[NSFileType] isEqualToString:NSFileTypeDirectory]) {
        return nil;
    }
    NSString *canonicalSparkle = [sparklePath stringByResolvingSymlinksInPath];
    if (![canonicalSparkle hasPrefix:expectedFrameworksPrefix] ||
        ![canonicalSparkle hasPrefix:canonicalFrameworks]) {
        return nil;
    }

    // Verify expected Sparkle 2 layout (Versions/Current -> B and required binaries/XPCs).
    NSString *currentLink = [sparklePath stringByAppendingPathComponent:@"Versions/Current"];
    NSString *linkTarget = [fm destinationOfSymbolicLinkAtPath:currentLink error:nil];
    if (![linkTarget isEqualToString:@"B"]) {
        return nil;
    }
    NSArray<NSString *> *requiredItems = @[
        @"Versions/B/Sparkle",
        @"Versions/B/Autoupdate",
        @"Versions/B/Updater.app",
        @"Versions/B/XPCServices/Installer.xpc",
        @"Versions/B/XPCServices/Downloader.xpc",
    ];
    for (NSString *rel in requiredItems) {
        NSString *itemPath = [sparklePath stringByAppendingPathComponent:rel];
        if (![fm fileExistsAtPath:itemPath]) {
            return nil;
        }
    }

    // Validate static code signature of the embedded framework before loading it.
    NSURL *frameworkURL = [NSURL fileURLWithPath:canonicalSparkle isDirectory:YES];
    SecStaticCodeRef staticCode = NULL;
    OSStatus createStatus = SecStaticCodeCreateWithPath(
        (__bridge CFURLRef)frameworkURL,
        kSecCSDefaultFlags,
        &staticCode
    );
    if (createStatus != errSecSuccess || staticCode == NULL) {
        return nil;
    }
    OSStatus checkStatus = SecStaticCodeCheckValidity(staticCode, kSecCSDefaultFlags, NULL);
    CFRelease(staticCode);
    if (checkStatus != errSecSuccess) {
        return nil;
    }

    NSBundle *sparkleBundle = [NSBundle bundleWithPath:canonicalSparkle];
    if (sparkleBundle == nil) {
        return nil;
    }
    if (![sparkleBundle.bundleIdentifier isEqualToString:@"org.sparkle-project.Sparkle"]) {
        return nil;
    }
    return sparkleBundle;
}

static NSString *plain_release_notes(NSString *raw) {
    if (![raw isKindOfClass:[NSString class]]) {
        return nil;
    }
    NSString *trimmed = [raw stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length == 0) {
        return nil;
    }
    // Strip any HTML tags defensively so Settings receives plain text only.
    NSRegularExpression *re = [NSRegularExpression
        regularExpressionWithPattern:@"<[^>]+>"
                             options:0
                               error:nil];
    NSString *stripped = re != nil
        ? [re stringByReplacingMatchesInString:trimmed
                                       options:0
                                         range:NSMakeRange(0, trimmed.length)
                                  withTemplate:@""]
        : trimmed;
    NSString *finalNotes = [stripped stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    return finalNotes.length > 0 ? finalNotes : nil;
}

static uint32_t classify_ns_check_error(NSError *error) {
    if (error == nil) {
        return SCRIBER_CHECK_ERR_OTHER;
    }
    NSError *cur = error;
    for (int depth = 0; depth < 6 && cur != nil; depth++) {
        NSString *domain = cur.domain;
        NSInteger code = cur.code;
        if ([domain isEqualToString:kSparkleErrorDomain]) {
            switch (code) {
                case kSUNoPublicDSAFoundError:
                case kSUInsufficientSigningError:
                case kSUInsecureFeedURLError:
                case kSUInvalidFeedURLError:
                case kSUAppcastParseError:
                case kSUAppcastError:
                case kSUResumeAppcastError:
                case kSUSignatureError:
                case kSUValidationError:
                case kSUNotValidUpdateError:
                    return SCRIBER_CHECK_ERR_FEED_OR_SIG;
            }
        }
        if ([domain isEqualToString:NSURLErrorDomain]) {
            switch (code) {
                case NSURLErrorCancelled:
                    return SCRIBER_CHECK_ERR_CANCELLED;
                case NSURLErrorSecureConnectionFailed:
                case NSURLErrorServerCertificateHasBadDate:
                case NSURLErrorServerCertificateUntrusted:
                case NSURLErrorServerCertificateHasUnknownRoot:
                case NSURLErrorServerCertificateNotYetValid:
                case NSURLErrorClientCertificateRejected:
                case NSURLErrorClientCertificateRequired:
                    return SCRIBER_CHECK_ERR_TLS;
                case NSURLErrorCannotFindHost:
                case NSURLErrorCannotConnectToHost:
                case NSURLErrorTimedOut:
                case NSURLErrorNetworkConnectionLost:
                case NSURLErrorDNSLookupFailed:
                case NSURLErrorNotConnectedToInternet:
                case NSURLErrorInternationalRoamingOff:
                case NSURLErrorCallIsActive:
                case NSURLErrorDataNotAllowed:
                    return SCRIBER_CHECK_ERR_UNREACHABLE_NETWORK;
                case NSURLErrorBadServerResponse:
                case NSURLErrorUserAuthenticationRequired:
                case NSURLErrorNoPermissionsToReadFile:
                    return SCRIBER_CHECK_ERR_HTTP;
                default:
                    break;
            }
        }
        if ([domain isEqualToString:NSPOSIXErrorDomain]) {
            if (code == EHOSTUNREACH || code == ENETUNREACH || code == ETIMEDOUT ||
                code == ECONNREFUSED || code == EPERM || code == EACCES) {
                return SCRIBER_CHECK_ERR_UNREACHABLE_NETWORK;
            }
        }
        cur = cur.userInfo[NSUnderlyingErrorKey];
    }
    return SCRIBER_CHECK_ERR_OTHER;
}

// ---- AppKit termination proxy ----------------------------------------------

@class ScriberSparkleBridge;
static __weak ScriberSparkleBridge *gActiveBridge = nil;
static IMP gOriginalShouldTerminateIMP = NULL;
static Class gSwizzledDelegateClass = Nil;

static NSApplicationTerminateReply scriber_swizzled_should_terminate(
    id self,
    SEL _cmd,
    NSApplication *sender
);

// ---- Silent SPUUserDriver + SPUUpdaterDelegate + bridge owner --------------

typedef void (^ScriberChoiceReplyBlock)(NSInteger choice);
typedef void (^ScriberCancelBlock)(void);

@interface ScriberSparkleBridge : NSObject
@property (nonatomic, assign) ScriberSparkleCallbacks callbacks;
@property (nonatomic, assign) BOOL tornDown;
@property (nonatomic, assign) BOOL started;
@property (nonatomic, assign) BOOL observersRegistered;
@property (nonatomic, assign) BOOL allowSparkleCheck;
@property (nonatomic, assign) BOOL sparkleTerminationAuthorized;
@property (nonatomic, assign) BOOL waitingForQuitCancel;
@property (nonatomic, assign) BOOL insideCancelForQuit;
@property (nonatomic, assign) uint64_t activeSessionId;
@property (nonatomic, assign) uint64_t quitSessionId;
@property (nonatomic, assign) uint64_t bytesDownloaded;
@property (nonatomic, assign) uint64_t bytesTotal;
@property (nonatomic, assign) BOOL hasBytesTotal;
@property (nonatomic, assign) uint32_t currentPhase; // 0=idle/check, 1=download, 2=verify, 3=ready, 4=installing
@property (nonatomic, strong) NSBundle *sparkleBundle;
@property (nonatomic, strong) id<ScriberSPUUpdater> updater;
@property (nonatomic, strong) NSTimer *checkTimer;
@property (nonatomic, strong) NSTimer *quitTimer;
@property (nonatomic, copy) ScriberChoiceReplyBlock pendingOfferReply;
@property (nonatomic, copy) ScriberChoiceReplyBlock pendingInstallReply;
@property (nonatomic, copy) ScriberCancelBlock pendingCancelBlock;
@property (nonatomic, assign) uint64_t pendingOfferSessionId;
@property (nonatomic, assign) uint64_t pendingInstallSessionId;
@property (nonatomic, assign) uint64_t pendingCancelSessionId;
@property (nonatomic, strong) id wakeObserver;
@property (nonatomic, strong) id foregroundObserver;
@end

@implementation ScriberSparkleBridge

- (void)clearOneShotBlocks {
    self.pendingOfferReply = nil;
    self.pendingInstallReply = nil;
    self.pendingCancelBlock = nil;
    self.pendingOfferSessionId = 0;
    self.pendingInstallSessionId = 0;
    self.pendingCancelSessionId = 0;
}

- (void)installAppKitTerminationHook {
    id delegate = [NSApp delegate];
    if (delegate == nil) {
        return;
    }
    Class cls = [delegate class];
    if (gSwizzledDelegateClass == cls) {
        return;
    }
    SEL sel = @selector(applicationShouldTerminate:);
    Method existing = class_getInstanceMethod(cls, sel);
    if (existing != NULL) {
        gOriginalShouldTerminateIMP = method_setImplementation(
            existing,
            (IMP)scriber_swizzled_should_terminate
        );
    } else {
        gOriginalShouldTerminateIMP = NULL;
        class_addMethod(
            cls,
            sel,
            (IMP)scriber_swizzled_should_terminate,
            "Q@:@"
        );
    }
    gSwizzledDelegateClass = cls;
}

- (NSApplicationTerminateReply)handleAppKitShouldTerminate:(NSApplication *)sender
                                              originalSelf:(id)origSelf
                                                       cmd:(SEL)origCmd {
    if (self.tornDown) {
        if (gOriginalShouldTerminateIMP != NULL) {
            typedef NSApplicationTerminateReply (*OrigFn)(id, SEL, NSApplication *);
            return ((OrigFn)gOriginalShouldTerminateIMP)(origSelf, origCmd, sender);
        }
        return NSTerminateNow;
    }
    BOOL sparkleAuth = self.sparkleTerminationAuthorized && self.currentPhase == 4;
    uint32_t decision = SCRIBER_QUIT_TERMINATE_CANCEL;
    if (self.callbacks.on_appkit_should_terminate != NULL) {
        decision = self.callbacks.on_appkit_should_terminate(self.callbacks.ctx, sparkleAuth);
    }
    // Validate decision against pinned ABI; unknown values fail closed.
    if (decision == SCRIBER_QUIT_TERMINATE_NOW) {
        if (gOriginalShouldTerminateIMP != NULL) {
            typedef NSApplicationTerminateReply (*OrigFn)(id, SEL, NSApplication *);
            return ((OrigFn)gOriginalShouldTerminateIMP)(origSelf, origCmd, sender);
        }
        return NSTerminateNow;
    }
    if (decision == SCRIBER_QUIT_TERMINATE_LATER) {
        return NSTerminateLater;
    }
    return NSTerminateCancel;
}

- (void)replyAppKitTerminateSignal:(uint32_t)signal {
    // Validate safe-exit signal against pinned ABI; anything other than ALLOW fails closed.
    BOOL allow = (signal == SCRIBER_SAFE_EXIT_ALLOW);
    if (signal != SCRIBER_SAFE_EXIT_ALLOW && signal != SCRIBER_SAFE_EXIT_ABORT) {
        allow = NO;
    }
    [NSApp replyToApplicationShouldTerminate:allow];
}

// ---- Native timer & wake/foreground observers ------------------------------

- (void)armCheckTimerSeconds:(uint64_t)delaySecs {
    [self.checkTimer invalidate];
    self.checkTimer = nil;
    if (self.tornDown) {
        return;
    }
    NSTimeInterval interval = (NSTimeInterval)(delaySecs > 0 ? delaySecs : 1);
    __weak typeof(self) weakSelf = self;
    self.checkTimer = [NSTimer timerWithTimeInterval:interval
                                             repeats:NO
                                               block:^(__unused NSTimer *timer) {
        __strong typeof(weakSelf) strongSelf = weakSelf;
        if (strongSelf == nil || strongSelf.tornDown) {
            return;
        }
        strongSelf.checkTimer = nil;
        if (strongSelf.callbacks.on_trigger != NULL) {
            strongSelf.callbacks.on_trigger(strongSelf.callbacks.ctx, SCRIBER_TRIGGER_TIMER);
        }
    }];
    [[NSRunLoop mainRunLoop] addTimer:self.checkTimer forMode:NSRunLoopCommonModes];
}

- (void)disarmCheckTimer {
    [self.checkTimer invalidate];
    self.checkTimer = nil;
}

- (void)armQuitTimeoutSession:(uint64_t)sessionId delaySecs:(uint64_t)delaySecs {
    [self.quitTimer invalidate];
    self.quitTimer = nil;
    if (self.tornDown) {
        return;
    }
    NSTimeInterval interval = (NSTimeInterval)(delaySecs > 0 ? delaySecs : 1);
    __weak typeof(self) weakSelf = self;
    self.quitTimer = [NSTimer timerWithTimeInterval:interval
                                            repeats:NO
                                              block:^(__unused NSTimer *timer) {
        __strong typeof(weakSelf) strongSelf = weakSelf;
        if (strongSelf == nil || strongSelf.tornDown) {
            return;
        }
        strongSelf.quitTimer = nil;
        if (strongSelf.waitingForQuitCancel && strongSelf.quitSessionId == sessionId) {
            strongSelf.waitingForQuitCancel = NO;
            strongSelf.quitSessionId = 0;
        }
        if (strongSelf.callbacks.on_quit_cancel_timeout != NULL) {
            strongSelf.callbacks.on_quit_cancel_timeout(strongSelf.callbacks.ctx, sessionId);
        }
    }];
    [[NSRunLoop mainRunLoop] addTimer:self.quitTimer forMode:NSRunLoopCommonModes];
}

- (void)disarmQuitTimeout {
    [self.quitTimer invalidate];
    self.quitTimer = nil;
}

- (void)registerObservers {
    if (self.tornDown || self.observersRegistered) {
        return;
    }
    self.observersRegistered = YES;
    __weak typeof(self) weakSelf = self;
    NSNotificationCenter *wsCenter = [[NSWorkspace sharedWorkspace] notificationCenter];
    self.wakeObserver = [wsCenter addObserverForName:NSWorkspaceDidWakeNotification
                                              object:nil
                                               queue:[NSOperationQueue mainQueue]
                                          usingBlock:^(__unused NSNotification *note) {
        __strong typeof(weakSelf) strongSelf = weakSelf;
        if (strongSelf == nil || strongSelf.tornDown) {
            return;
        }
        if (strongSelf.callbacks.on_trigger != NULL) {
            strongSelf.callbacks.on_trigger(strongSelf.callbacks.ctx, SCRIBER_TRIGGER_WAKE);
        }
    }];
    self.foregroundObserver = [[NSNotificationCenter defaultCenter]
        addObserverForName:NSApplicationDidBecomeActiveNotification
                    object:nil
                     queue:[NSOperationQueue mainQueue]
                usingBlock:^(__unused NSNotification *note) {
        __strong typeof(weakSelf) strongSelf = weakSelf;
        if (strongSelf == nil || strongSelf.tornDown) {
            return;
        }
        if (strongSelf.callbacks.on_trigger != NULL) {
            strongSelf.callbacks.on_trigger(strongSelf.callbacks.ctx, SCRIBER_TRIGGER_FOREGROUND);
        }
    }];
}

- (void)unregisterObservers {
    if (self.wakeObserver != nil) {
        [[[NSWorkspace sharedWorkspace] notificationCenter] removeObserver:self.wakeObserver];
        self.wakeObserver = nil;
    }
    if (self.foregroundObserver != nil) {
        [[NSNotificationCenter defaultCenter] removeObserver:self.foregroundObserver];
        self.foregroundObserver = nil;
    }
    self.observersRegistered = NO;
}

- (void)teardown {
    if (self.tornDown) {
        return;
    }
    self.tornDown = YES;
    self.waitingForQuitCancel = NO;
    self.quitSessionId = 0;
    self.insideCancelForQuit = NO;
    ScriberSparkleCallbacks emptyCallbacks;
    memset(&emptyCallbacks, 0, sizeof(emptyCallbacks));
    self.callbacks = emptyCallbacks;
    [self disarmCheckTimer];
    [self disarmQuitTimeout];
    [self unregisterObservers];
    if (self.pendingOfferReply != nil) {
        ScriberChoiceReplyBlock reply = self.pendingOfferReply;
        self.pendingOfferReply = nil;
        reply(ScriberSparkleChoiceDismiss);
    }
    if (self.pendingInstallReply != nil) {
        ScriberChoiceReplyBlock reply = self.pendingInstallReply;
        self.pendingInstallReply = nil;
        reply(ScriberSparkleChoiceSkip);
    }
    if (self.pendingCancelBlock != nil) {
        ScriberCancelBlock cancel = self.pendingCancelBlock;
        self.pendingCancelBlock = nil;
        cancel();
    }
    [self clearOneShotBlocks];
    if (gActiveBridge == self) {
        gActiveBridge = nil;
    }
}

// ---- SPUUpdaterDelegate methods --------------------------------------------

- (BOOL)updater:(__unused id)updater
    mayPerformUpdateCheck:(__unused NSInteger)updateCheck
                     error:(NSError **)error {
    if (!self.tornDown && self.allowSparkleCheck) {
        return YES;
    }
    if (error != NULL) {
        *error = [NSError errorWithDomain:@"ScriberSparkleBridge"
                                     code:1
                                 userInfo:@{NSLocalizedDescriptionKey: @"Scriber has not authorized this update check."}];
    }
    return NO;
}

- (BOOL)updaterShouldPromptForPermissionToCheckForUpdates:(__unused id)updater {
    return NO;
}

- (BOOL)updater:(__unused id)updater shouldDownloadReleaseNotesForUpdate:(__unused id)item {
    return NO;
}

- (void)updaterWillRelaunchApplication:(__unused id)updater {
    if (!self.tornDown && self.currentPhase == 4) {
        self.sparkleTerminationAuthorized = YES;
    }
}

- (void)updater:(__unused id)updater
    didFinishUpdateCycleForUpdateCheck:(__unused NSInteger)updateCheck
                                 error:(__unused NSError *)error {
    self.allowSparkleCheck = NO;
    if (self.tornDown) {
        return;
    }
    if (self.waitingForQuitCancel) {
        uint64_t qsid = self.quitSessionId;
        self.waitingForQuitCancel = NO;
        self.quitSessionId = 0;
        [self clearOneShotBlocks];
        if (!self.insideCancelForQuit && self.callbacks.on_quit_cancel_confirmed != NULL) {
            self.callbacks.on_quit_cancel_confirmed(self.callbacks.ctx, qsid);
        }
    }
}

- (void)updater:(__unused id)updater didAbortWithError:(NSError *)error {
    self.allowSparkleCheck = NO;
    if (self.tornDown) {
        return;
    }
    if (self.waitingForQuitCancel) {
        return;
    }
    uint32_t phase = self.currentPhase;
    if ((phase == 2 || phase == 4) &&
        [error.domain isEqualToString:kSparkleErrorDomain] &&
        (error.code == kSUInstallationCanceledError ||
         error.code == kSUInstallationAuthorizeLaterError)) {
        uint64_t sid = self.activeSessionId;
        self.currentPhase = 0;
        [self clearOneShotBlocks];
        if (self.callbacks.on_install_auth_cancelled != NULL) {
            self.callbacks.on_install_auth_cancelled(self.callbacks.ctx, sid, false);
        }
    }
}

// ---- Silent SPUUserDriver methods (zero Sparkle UI) ------------------------

- (void)showUpdatePermissionRequest:(__unused id)request
                              reply:(void (^)(id))reply {
    // Never let Sparkle self-enroll in automatic checks or system profiles.
    Class responseClass = NSClassFromString(@"SUUpdatePermissionResponse");
    if (responseClass != Nil && reply != NULL) {
        id resp = ((id (*)(id, SEL, BOOL, BOOL))objc_msgSend)(
            [responseClass alloc],
            NSSelectorFromString(@"initWithAutomaticUpdateChecks:sendSystemProfile:"),
            NO,
            NO
        );
        reply(resp);
    }
}

- (void)showUserInitiatedUpdateCheckWithCancellation:(void (^)(void))cancellation {
    if (self.tornDown) {
        if (cancellation != NULL) {
            cancellation();
        }
        return;
    }
    self.pendingCancelBlock = cancellation;
    self.pendingCancelSessionId = self.activeSessionId;
}

- (void)showUpdateFoundWithAppcastItem:(id<ScriberSPUAppcastItem>)appcastItem
                                 state:(__unused id)state
                                 reply:(void (^)(NSInteger))reply {
    if (self.tornDown || self.waitingForQuitCancel) {
        if (reply != NULL) {
            reply(ScriberSparkleChoiceDismiss);
        }
        return;
    }
    self.pendingCancelBlock = nil;
    self.pendingCancelSessionId = 0;
    // Sparkle 2.10.1's SPUAppcastSigningValidationStatusSucceeded is 1.
    if (([appcastItem respondsToSelector:@selector(signingValidationStatus)] &&
         [appcastItem signingValidationStatus] != 1) ||
        ([appcastItem respondsToSelector:@selector(isInformationOnlyUpdate)] &&
         [appcastItem isInformationOnlyUpdate])) {
        uint64_t sid = self.activeSessionId;
        self.currentPhase = 0;
        if (reply != NULL) {
            reply(ScriberSparkleChoiceDismiss);
        }
        if (self.callbacks.on_check_error != NULL) {
            self.callbacks.on_check_error(self.callbacks.ctx, sid, SCRIBER_CHECK_ERR_FEED_OR_SIG);
        }
        return;
    }
    self.pendingOfferReply = reply;
    self.pendingOfferSessionId = self.activeSessionId;

    NSString *version = [appcastItem respondsToSelector:@selector(displayVersionString)]
        ? [appcastItem displayVersionString]
        : nil;
    NSString *build = [appcastItem respondsToSelector:@selector(versionString)]
        ? [appcastItem versionString]
        : nil;
    NSString *rawNotes = [appcastItem respondsToSelector:@selector(itemDescription)]
        ? [appcastItem itemDescription]
        : nil;
    NSString *notes = plain_release_notes(rawNotes);

    if (self.callbacks.on_update_found != NULL) {
        self.callbacks.on_update_found(
            self.callbacks.ctx,
            self.activeSessionId,
            version != nil ? [version UTF8String] : "",
            build != nil ? [build UTF8String] : "",
            notes != nil ? [notes UTF8String] : NULL
        );
    }
}

- (void)showUpdateReleaseNotesWithDownloadData:(__unused id)downloadData {
    // Plain release notes are read from the appcast item only; never render HTML.
}

- (void)showUpdateReleaseNotesFailedToDownloadWithError:(__unused NSError *)error {
    // Ignored: plain release notes are optional.
}

- (void)showUpdateNotFoundWithError:(__unused NSError *)error
                    acknowledgement:(void (^)(void))acknowledgement {
    self.pendingCancelBlock = nil;
    self.pendingCancelSessionId = 0;
    if (acknowledgement != NULL) {
        acknowledgement();
    }
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    self.currentPhase = 0;
    if (self.callbacks.on_no_update != NULL) {
        self.callbacks.on_no_update(self.callbacks.ctx, self.activeSessionId);
    }
}

- (void)showUpdaterError:(NSError *)error
         acknowledgement:(void (^)(void))acknowledgement {
    uint64_t sid = self.activeSessionId;
    uint32_t phase = self.currentPhase;
    self.currentPhase = 0;
    [self clearOneShotBlocks];
    if (acknowledgement != NULL) {
        acknowledgement();
    }
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    if (phase == 0) {
        if (self.callbacks.on_check_error != NULL) {
            self.callbacks.on_check_error(self.callbacks.ctx, sid, classify_ns_check_error(error));
        }
        return;
    }

    BOOL sparkleError = [error.domain isEqualToString:kSparkleErrorDomain];
    NSInteger code = error.code;
    if ((phase == 2 || phase == 3 || phase == 4) && sparkleError &&
        (code == kSUInstallationCanceledError || code == kSUInstallationAuthorizeLaterError)) {
        if (self.callbacks.on_install_auth_cancelled != NULL) {
            self.callbacks.on_install_auth_cancelled(self.callbacks.ctx, sid, false);
        }
        return;
    }

    uint32_t phaseError;
    switch (phase) {
        case 1:
            phaseError = sparkleError && (code == kSUUnarchivingError ||
                         code == kSUSignatureError || code == kSUValidationError)
                ? SCRIBER_PHASE_ERR_VERIFY : SCRIBER_PHASE_ERR_DOWNLOAD;
            break;
        case 2:
            phaseError = SCRIBER_PHASE_ERR_VERIFY;
            break;
        case 3:
        case 4:
            phaseError = sparkleError && code == kSURelaunchError
                ? SCRIBER_PHASE_ERR_RELAUNCH : SCRIBER_PHASE_ERR_SWAP;
            break;
        default:
            return;
    }
    if (self.callbacks.on_phase_error != NULL) {
        self.callbacks.on_phase_error(self.callbacks.ctx, sid, phaseError);
    }
}

- (void)showDownloadInitiatedWithCancellation:(void (^)(void))cancellation {
    if (self.tornDown || self.waitingForQuitCancel) {
        if (cancellation != NULL) {
            cancellation();
        }
        return;
    }
    self.currentPhase = 1;
    self.bytesDownloaded = 0;
    self.bytesTotal = 0;
    self.hasBytesTotal = NO;
    self.pendingCancelBlock = cancellation;
    self.pendingCancelSessionId = self.activeSessionId;
}

- (void)showDownloadDidReceiveExpectedContentLength:(uint64_t)expectedContentLength {
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    if (expectedContentLength > 0) {
        self.bytesTotal = expectedContentLength;
        self.hasBytesTotal = YES;
    } else {
        self.bytesTotal = 0;
        self.hasBytesTotal = NO;
    }
    if (self.callbacks.on_download_progress != NULL) {
        self.callbacks.on_download_progress(
            self.callbacks.ctx,
            self.activeSessionId,
            self.bytesDownloaded,
            self.bytesTotal,
            self.hasBytesTotal
        );
    }
}

- (void)showDownloadDidReceiveDataOfLength:(uint64_t)length {
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    if (UINT64_MAX - self.bytesDownloaded < length) {
        self.bytesDownloaded = UINT64_MAX;
    } else {
        self.bytesDownloaded += length;
    }
    if (self.callbacks.on_download_progress != NULL) {
        self.callbacks.on_download_progress(
            self.callbacks.ctx,
            self.activeSessionId,
            self.bytesDownloaded,
            self.bytesTotal,
            self.hasBytesTotal
        );
    }
}

- (void)showDownloadDidStartExtractingUpdate {
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    self.currentPhase = 2;
    self.pendingCancelBlock = nil;
    self.pendingCancelSessionId = 0;
    if (self.callbacks.on_verifying != NULL) {
        self.callbacks.on_verifying(self.callbacks.ctx, self.activeSessionId);
    }
}

- (void)showExtractionReceivedProgress:(__unused double)progress {
    // Verification progress remains in Verifying until ready to install.
}

- (void)showReadyToInstallAndRelaunch:(void (^)(NSInteger))reply {
    if (self.tornDown || self.waitingForQuitCancel) {
        if (reply != NULL) {
            reply(ScriberSparkleChoiceSkip);
        }
        return;
    }
    self.currentPhase = 3;
    self.pendingInstallReply = reply;
    self.pendingInstallSessionId = self.activeSessionId;
    if (self.callbacks.on_ready_to_install != NULL) {
        self.callbacks.on_ready_to_install(self.callbacks.ctx, self.activeSessionId);
    }
}

- (void)showInstallingUpdateWithApplicationTerminated:(__unused BOOL)applicationTerminated
                           retryTerminatingApplication:(__unused void (^)(void))retryTerminatingApplication {
    // Explicit install handoff is underway; Sparkle terminates the app cleanly.
}

- (void)showUpdateInstalledAndRelaunched:(BOOL)relaunched
                         acknowledgement:(void (^)(void))acknowledgement {
    uint64_t sid = self.activeSessionId;
    self.currentPhase = 0;
    [self clearOneShotBlocks];
    if (acknowledgement != NULL) {
        acknowledgement();
    }
    if (self.tornDown || self.waitingForQuitCancel) {
        return;
    }
    if (!relaunched && self.callbacks.on_phase_error != NULL) {
        self.callbacks.on_phase_error(
            self.callbacks.ctx,
            sid,
            SCRIBER_PHASE_ERR_RELAUNCH
        );
    }
}

- (void)dismissUpdateInstallation {
    uint64_t qsid = self.quitSessionId;
    BOOL wasQuitting = self.waitingForQuitCancel;
    self.waitingForQuitCancel = NO;
    self.quitSessionId = 0;
    self.currentPhase = 0;
    [self clearOneShotBlocks];
    if (!self.tornDown && wasQuitting && !self.insideCancelForQuit &&
        self.callbacks.on_quit_cancel_confirmed != NULL) {
        self.callbacks.on_quit_cancel_confirmed(self.callbacks.ctx, qsid);
    }
}

@end

static NSApplicationTerminateReply scriber_swizzled_should_terminate(
    id self,
    SEL _cmd,
    NSApplication *sender
) {
    ScriberSparkleBridge *bridge = gActiveBridge;
    if (bridge != nil) {
        return [bridge handleAppKitShouldTerminate:sender originalSelf:self cmd:_cmd];
    }
    if (gOriginalShouldTerminateIMP != NULL) {
        typedef NSApplicationTerminateReply (*OrigFn)(id, SEL, NSApplication *);
        return ((OrigFn)gOriginalShouldTerminateIMP)(self, _cmd, sender);
    }
    return NSTerminateNow;
}

// ---- Exported C ABI (called exclusively from src/macos.rs) -----------------

ScriberSparkleProbeResult scriber_sparkle_probe(void) {
    ScriberSparkleProbeResult res;
    memset(&res, 0, sizeof(res));
    res.abi_version = SCRIBER_SPARKLE_ABI_VERSION;

    @autoreleasepool {
        NSBundle *mainBundle = [NSBundle mainBundle];
        NSDictionary *info = mainBundle.infoDictionary;
        if (mainBundle == nil || info == nil) {
            return res;
        }
        NSString *version = info[@"CFBundleShortVersionString"];
        NSString *build = info[@"CFBundleVersion"];
        NSString *channel = info[@"ScriberUpdateChannel"];
        NSString *feedUrl = info[@"SUFeedURL"];
        NSString *pubKey = info[@"SUPublicEDKey"];

        if (![version isKindOfClass:[NSString class]] || version.length == 0) {
            return res;
        }
        if (!is_positive_decimal_string(build)) {
            return res;
        }
        uint32_t channelCode = 0;
        if ([channel isKindOfClass:[NSString class]] && [channel isEqualToString:@"stable"]) {
            channelCode = SCRIBER_CHANNEL_STABLE;
        } else if ([channel isKindOfClass:[NSString class]] && [channel isEqualToString:@"preview"]) {
            channelCode = SCRIBER_CHANNEL_PREVIEW;
        } else {
            return res;
        }
        NSString *feedHost = validate_https_feed_host(feedUrl);
        if (feedHost == nil) {
            return res;
        }
        if (!is_valid_ed25519_public_key_base64(pubKey)) {
            return res;
        }
        if (!is_plist_bool_true(info, @"SUVerifyUpdateBeforeExtraction") ||
            !is_plist_bool_true(info, @"SURequireSignedFeed")) {
            return res;
        }
        NSBundle *sparkleBundle = validate_embedded_sparkle_bundle(mainBundle);
        if (sparkleBundle == nil) {
            return res;
        }

        res.configured = 1u;
        res.channel = channelCode;
        res.feed_is_private = is_private_host(feedHost) ? 1u : 0u;
        res.installed_version = dup_nsstring(version);
        res.installed_build = dup_nsstring(build);
        res.feed_host = dup_nsstring(feedHost);
    }
    return res;
}

void scriber_sparkle_probe_free(ScriberSparkleProbeResult res) {
    free(res.installed_version);
    free(res.installed_build);
    free(res.feed_host);
}

void *scriber_sparkle_create_and_start(ScriberSparkleCallbacks callbacks) {
    if (callbacks.abi_version != SCRIBER_SPARKLE_ABI_VERSION) {
        return NULL;
    }
    __block void *handle = NULL;
    run_on_main_sync(^{
        NSBundle *mainBundle = [NSBundle mainBundle];
        NSBundle *sparkleBundle = validate_embedded_sparkle_bundle(mainBundle);
        if (sparkleBundle == nil) {
            return;
        }
        NSError *loadErr = nil;
        if (![sparkleBundle loadAndReturnError:&loadErr]) {
            return;
        }
        Class updaterClass = NSClassFromString(@"SPUUpdater");
        if (updaterClass == Nil || [NSBundle bundleForClass:updaterClass] != sparkleBundle) {
            return;
        }

        ScriberSparkleBridge *bridge = [[ScriberSparkleBridge alloc] init];
        bridge.callbacks = callbacks;
        bridge.sparkleBundle = sparkleBundle;

        id<ScriberSPUUpdater> updater = [(id<ScriberSPUUpdater>)[updaterClass alloc]
            initWithHostBundle:mainBundle
             applicationBundle:mainBundle
                    userDriver:bridge
                      delegate:bridge];
        if (updater == nil) {
            return;
        }
        // Scriber's UpdatePolicy + native timer own scheduling and downloads.
        [updater clearFeedURLFromUserDefaults];
        [updater setSendsSystemProfile:NO];
        [updater setAutomaticallyChecksForUpdates:NO];
        [updater setAutomaticallyDownloadsUpdates:NO];

        NSError *startErr = nil;
        if (![updater startUpdater:&startErr]) {
            return;
        }
        bridge.updater = updater;
        bridge.started = YES;
        gActiveBridge = bridge;
        [bridge installAppKitTerminationHook];
        handle = (__bridge_retained void *)bridge;
    });
    return handle;
}

void scriber_sparkle_arm_timer(void *handle, uint64_t delay_secs) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge armCheckTimerSeconds:delay_secs];
    });
}

void scriber_sparkle_disarm_timer(void *handle) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge disarmCheckTimer];
    });
}

void scriber_sparkle_register_observers(void *handle) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge registerObservers];
    });
}

void scriber_sparkle_unregister_observers(void *handle) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge unregisterObservers];
    });
}

bool scriber_sparkle_start_check(void *handle, uint64_t session_id) {
    if (handle == NULL) {
        return false;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    __block bool started = false;
    run_on_main_sync(^{
        if (bridge.tornDown || !bridge.started || bridge.updater == nil) {
            return;
        }
        if (gSwizzledDelegateClass == Nil) {
            [bridge installAppKitTerminationHook];
        }
        bridge.allowSparkleCheck = YES;
        if (![bridge.updater canCheckForUpdates]) {
            bridge.allowSparkleCheck = NO;
            return;
        }
        bridge.activeSessionId = session_id;
        bridge.currentPhase = 0;
        [bridge.updater checkForUpdates];
        started = true;
    });
    return started;
}

bool scriber_sparkle_reply_offer(void *handle, uint64_t session_id, bool download) {
    if (handle == NULL) {
        return false;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    __block bool replied = false;
    run_on_main_sync(^{
        if (bridge.tornDown || bridge.pendingOfferReply == nil ||
            bridge.pendingOfferSessionId != session_id) {
            return;
        }
        ScriberChoiceReplyBlock reply = bridge.pendingOfferReply;
        bridge.pendingOfferReply = nil;
        bridge.pendingOfferSessionId = 0;
        if (download) {
            bridge.currentPhase = 1;
            reply(ScriberSparkleChoiceInstall);
        } else {
            bridge.currentPhase = 0;
            reply(ScriberSparkleChoiceDismiss);
        }
        replied = true;
    });
    return replied;
}

bool scriber_sparkle_reply_install(void *handle, uint64_t session_id) {
    if (handle == NULL) {
        return false;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    __block bool replied = false;
    run_on_main_sync(^{
        if (bridge.tornDown || bridge.pendingInstallReply == nil ||
            bridge.pendingInstallSessionId != session_id) {
            return;
        }
        ScriberChoiceReplyBlock reply = bridge.pendingInstallReply;
        bridge.pendingInstallReply = nil;
        bridge.pendingInstallSessionId = 0;
        bridge.currentPhase = 4;
        reply(ScriberSparkleChoiceInstall);
        replied = true;
    });
    return replied;
}

uint32_t scriber_sparkle_cancel_for_quit(void *handle, uint64_t session_id) {
    if (handle == NULL) {
        return SCRIBER_QUIT_CANCEL_SAFE_NOW;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    __block uint32_t outcome = SCRIBER_QUIT_CANCEL_FAILED;
    run_on_main_sync(^{
        if (bridge.tornDown || bridge.updater == nil) {
            outcome = SCRIBER_QUIT_CANCEL_SAFE_NOW;
            return;
        }
        if (![bridge.updater sessionInProgress] &&
            bridge.pendingOfferReply == nil &&
            bridge.pendingInstallReply == nil &&
            bridge.pendingCancelBlock == nil) {
            outcome = SCRIBER_QUIT_CANCEL_SAFE_NOW;
            return;
        }
        bridge.waitingForQuitCancel = YES;
        bridge.quitSessionId = session_id;
        bridge.insideCancelForQuit = YES;
        BOOL issued = NO;
        if (bridge.pendingInstallReply != nil && bridge.pendingInstallSessionId == session_id) {
            ScriberChoiceReplyBlock reply = bridge.pendingInstallReply;
            bridge.pendingInstallReply = nil;
            bridge.pendingInstallSessionId = 0;
            reply(ScriberSparkleChoiceSkip);
            issued = YES;
        } else if (bridge.pendingOfferReply != nil && bridge.pendingOfferSessionId == session_id) {
            ScriberChoiceReplyBlock reply = bridge.pendingOfferReply;
            bridge.pendingOfferReply = nil;
            bridge.pendingOfferSessionId = 0;
            reply(ScriberSparkleChoiceDismiss);
            issued = YES;
        } else if (bridge.pendingCancelBlock != nil && bridge.pendingCancelSessionId == session_id) {
            ScriberCancelBlock cancel = bridge.pendingCancelBlock;
            bridge.pendingCancelBlock = nil;
            bridge.pendingCancelSessionId = 0;
            cancel();
            issued = YES;
        }
        bridge.insideCancelForQuit = NO;
        if (!issued) {
            if (![bridge.updater sessionInProgress]) {
                bridge.waitingForQuitCancel = NO;
                bridge.quitSessionId = 0;
                [bridge clearOneShotBlocks];
                outcome = SCRIBER_QUIT_CANCEL_SAFE_NOW;
                return;
            }
            if (bridge.currentPhase == 2) {
                // Extraction/verification has no cancel block; wait for
                // showReadyToInstallAndRelaunch: to reply Skip (or error/timeout).
                outcome = SCRIBER_QUIT_CANCEL_PENDING;
                return;
            }
            bridge.waitingForQuitCancel = NO;
            bridge.quitSessionId = 0;
            outcome = SCRIBER_QUIT_CANCEL_FAILED;
            return;
        }
        if (!bridge.waitingForQuitCancel) {
            // Cancel synchronously triggered dismissUpdateInstallation / cycle end.
            outcome = SCRIBER_QUIT_CANCEL_SAFE_NOW;
        } else {
            outcome = SCRIBER_QUIT_CANCEL_PENDING;
        }
    });
    return outcome;
}

void scriber_sparkle_arm_quit_timeout(void *handle, uint64_t session_id, uint64_t delay_secs) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge armQuitTimeoutSession:session_id delaySecs:delay_secs];
    });
}

void scriber_sparkle_disarm_quit_timeout(void *handle) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge disarmQuitTimeout];
    });
}

void scriber_sparkle_reply_appkit_terminate(void *handle, uint32_t safe_exit_signal) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_async(^{
        [bridge replyAppKitTerminateSignal:safe_exit_signal];
    });
}

void scriber_sparkle_teardown(void *handle) {
    if (handle == NULL) {
        return;
    }
    ScriberSparkleBridge *bridge = (__bridge ScriberSparkleBridge *)handle;
    run_on_main_sync(^{
        [bridge teardown];
    });
}

void scriber_sparkle_destroy(void *handle) {
    if (handle == NULL) {
        return;
    }
    run_on_main_sync(^{
        ScriberSparkleBridge *bridge = (__bridge_transfer ScriberSparkleBridge *)handle;
        [bridge teardown];
    });
}
