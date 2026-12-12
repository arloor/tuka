// Test executable only. No private framework linkage or display changes by default.
#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#import <sys/file.h>
#import <signal.h>

@interface NSObject (ProbeDisplay)
- (instancetype)initWithDescriptor:(id)descriptor;
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(double)rate;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
- (void)setSizeInMillimeters:(CGSize)size;
- (void)setQueue:(dispatch_queue_t)queue;
@end

static volatile sig_atomic_t cancelled;
static void stop(int signalNumber) { (void)signalNumber; cancelled = 1; }

static BOOL available(void) {
    NSDictionary *required = @{
        @"CGVirtualDisplay": @[@"initWithDescriptor:", @"applySettings:", @"displayID"],
        @"CGVirtualDisplayMode": @[@"initWithWidth:height:refreshRate:"],
        @"CGVirtualDisplaySettings": @[@"setModes:", @"setHiDPI:"],
        @"CGVirtualDisplayDescriptor": @[@"setQueue:", @"setName:", @"setSizeInMillimeters:",
            @"setMaxPixelsWide:", @"setMaxPixelsHigh:", @"setProductID:", @"setVendorID:", @"setSerialNum:"]
    };
    for (NSString *name in required) {
        Class cls = NSClassFromString(name);
        for (NSString *method in required[name]) {
            if (!cls || !class_getInstanceMethod(cls, NSSelectorFromString(method))) {
                fprintf(stderr, "missing %s.%s\n", name.UTF8String, method.UTF8String);
                return NO;
            }
        }
    }
    return YES;
}

// Preserve all original outputs, including their pixel modes, origins and primary status.
static BOOL fail(const char *reason) {
    fprintf(stderr, "display probe: %s\n", reason);
    return NO;
}

static NSDictionary *graph(CGDirectDisplayID extra, BOOL *online) {
    CGDirectDisplayID ids[32];
    uint32_t n = 0;
    if (CGGetOnlineDisplayList(32, ids, &n) || n == 0 || n >= 32) return nil;
    NSMutableDictionary *result = [NSMutableDictionary dictionary];
    for (uint32_t i = 0; i < n; ++i) {
        CGDirectDisplayID d = ids[i];
        if (CGDisplayIsInMirrorSet(d)) { fail("mirroring detected"); return nil; }
        if (d == extra && online) { *online = YES; continue; }
        if (!CGDisplayIsActive(d)) { fail("original display inactive"); return nil; }
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(d);
        if (!mode) { fail("original display mode unavailable"); return nil; }
        result[@(d)] = @[@(CGDisplayIsMain(d)), NSStringFromRect(CGDisplayBounds(d)),
            @(CGDisplayModeGetPixelWidth(mode)), @(CGDisplayModeGetPixelHeight(mode)),
            @(CGDisplayModeGetIODisplayModeID(mode)), @(CGDisplayModeGetRefreshRate(mode))];
        CGDisplayModeRelease(mode);
    }
    return result;
}

static BOOL unchanged(NSDictionary *before, NSDictionary *now, NSNumber *extra) {
    if (!before.count || !now.count || (extra && (before[extra] || !now[extra]))) return NO;
    NSMutableDictionary *physical = now.mutableCopy;
    if (extra) [physical removeObjectForKey:extra];
    return [before isEqual:physical];
}

static BOOL expectedMode(size_t width, size_t height, size_t pixelsWide, size_t pixelsHigh, double rate) {
    return width == 1440 && height == 900 && pixelsWide == width && pixelsHigh == height && fabs(rate - 30) < 0.01;
}

// A virtual output can be active without a CGDisplayMode. In that case
// require independent backing-size and fixed refresh-interval evidence.
static BOOL verifiedScreen(CGDirectDisplayID d, BOOL log) {
    if (@available(macOS 12, *)) {
        for (NSScreen *screen in NSScreen.screens) {
            if ([screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue] != d) continue;
            CGRect bounds = CGDisplayBounds(d);
            double min = screen.minimumRefreshInterval, max = screen.maximumRefreshInterval;
            if (log) fprintf(stderr, "NSScreen id=%u bounds=%s pixels=%zux%zu scale=%.2f intervals=%.6f..%.6f\n",
                d, NSStringFromRect(bounds).UTF8String, CGDisplayPixelsWide(d), CGDisplayPixelsHigh(d),
                screen.backingScaleFactor, min, max);
            return CGSizeEqualToSize(bounds.size, screen.frame.size) && screen.backingScaleFactor == 1
                && bounds.size.width == 1440 && bounds.size.height == 900 && min > 0 && min == max
                && expectedMode(1440, 900, CGDisplayPixelsWide(d), CGDisplayPixelsHigh(d), 1 / min);
        }
    }
    return NO;
}

static BOOL mountOnce(NSDictionary *before, BOOL applicationTest, BOOL matrix) {
    pid_t parent = getppid();
    NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (!front || !before || parent <= 1 || cancelled) return fail("preflight failed");
    id descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
    // Keep registration callbacks independent of the main sampling loop.
    [descriptor setQueue:dispatch_queue_create("dev.arloor.display-probe", DISPATCH_QUEUE_SERIAL)];
    [descriptor setSizeInMillimeters:CGSizeMake(340, 213)];
    [descriptor setValuesForKeysWithDictionary:@{@"name": @"Tuka Test Only", @"maxPixelsWide": @1440,
        @"maxPixelsHigh": @900, @"productID": @17236, @"vendorID": @6353, @"serialNum": @1}];
    id mode = [[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:1440 height:900 refreshRate:30];
    if (!mode) return fail("mode creation failed");
    id settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
    [settings setValue:@[mode] forKey:@"modes"];
    [settings setValue:@0 forKey:@"hiDPI"];
    __attribute__((objc_precise_lifetime)) id display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    if (!display) return fail("registration failed");
    if (![display applySettings:settings]) return fail("settings rejected");
    CGDirectDisplayID d = [display displayID];
    if (!d || before[@(d)]) return fail("invalid virtual ID");
    const double started = NSProcessInfo.processInfo.systemUptime;
    int previousState = -1;
    BOOL handedOff = NO;
    const double duration = matrix ? 56 : (applicationTest ? 8 : 2);
    double ready = 0;
    int samples = 0, pending = 0;
    while (YES) {
        @autoreleasepool {
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
            if (cancelled || getppid() != parent) return fail("cancelled or parent exited");
            if (!front.active) {
                NSRunningApplication *next = NSWorkspace.sharedWorkspace.frontmostApplication;
                if (!matrix || !ready || handedOff || !next.active ||
                    ![next.bundleIdentifier isEqualToString:@"dev.arloor.strict-fixture"]) return fail("foreground changed");
                front = next;
                handedOff = YES;
                fprintf(stderr, "guard pid=%d\n", next.processIdentifier);
            }
            BOOL online = NO;
            NSDictionary *physical = graph(d, &online);
            if (!unchanged(before, physical, nil)) {
                fprintf(stderr, "physical mismatch: %s\n", physical.description.UTF8String ?: "unavailable");
                return NO;
            }
            CGEventRef event = CGEventCreate(NULL);
            if (!event) return fail("cursor unavailable");
            CGPoint cursor = CGEventGetLocation(event);
            CFRelease(event);
            if (online && (CGDisplayIsMain(d) || CGRectContainsPoint(CGDisplayBounds(d), cursor)))
                return fail("virtual display became primary or cursor entered");
            BOOL active = online && CGDisplayIsActive(d);
            CGDisplayModeRef current = online ? CGDisplayCopyDisplayMode(d) : NULL;
            double now = NSProcessInfo.processInfo.systemUptime;
            int state = online + 2 * active + 4 * (current != NULL);
            if (state != previousState) {
                fprintf(stderr, "registration id=%u elapsed=%.3f online=%d active=%d readable=%d\n",
                        d, now - started, online, active, current != NULL);
                previousState = state;
            }
            BOOL screenVerified = active && !current && verifiedScreen(d, !ready && pending % 40 == 0);
            if ((!current && !screenVerified) || !active) {
                if (current) CGDisplayModeRelease(current);
                if (ready || now - started >= 3) return fail("registration incomplete or lost");
                ++pending;
                continue;
            }
            BOOL matches = screenVerified || expectedMode(CGDisplayModeGetWidth(current), CGDisplayModeGetHeight(current),
                CGDisplayModeGetPixelWidth(current), CGDisplayModeGetPixelHeight(current), CGDisplayModeGetRefreshRate(current));
            if (!matches) fprintf(stderr, "unexpected virtual mode: %zux%zu %.3f Hz\n", CGDisplayModeGetPixelWidth(current),
                                  CGDisplayModeGetPixelHeight(current), CGDisplayModeGetRefreshRate(current));
            if (current) CGDisplayModeRelease(current);
            if (!matches) return NO;
            if (!ready) {
                fprintf(stderr, "mode source: %s\n", current ? "CGDisplayMode" : "NSScreen + CG geometry");
                ready = now;
                printf("ready id=%u pending=%d bounds=%s 1440x900 1x 30Hz\n", d, pending, NSStringFromRect(CGDisplayBounds(d)).UTF8String);
                fflush(stdout);
            }
            ++samples;
            if (now - ready >= duration && samples >= 100) {
                printf("observed %.3fs samples=%d\n", now - ready, samples);
                return YES;
            }
            if (now - ready > duration + 0.5) return fail("too few stable samples");
        }
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc == 2 && !strcmp(argv[1], "--self-test")) {
            NSDictionary *base = @{@1: @"main"};
            BOOL ok = expectedMode(1440, 900, 1440, 900, 30) && !expectedMode(1440, 900, 2880, 1800, 30)
                && !expectedMode(1440, 900, 1440, 900, 60) && unchanged(base, base, nil) && unchanged(base, @{@1:@"main", @2:@"test"}, @2)
                && !unchanged(base, @{@1:@"changed", @2:@"test"}, @2) && !unchanged(base, base, @2)
                && !unchanged(base, @{@1:@"main", @2:@"residue"}, nil) && !unchanged(nil, nil, nil);
            return ok ? 0 : 1;
        }
        if (!available()) return 2;
        if (argc == 1) { puts("runtime available; no display created"); return 0; }
        BOOL applicationTest = argc == 2 && !strcmp(argv[1], "--confirmed-app-display");
        BOOL matrix = argc == 2 && !strcmp(argv[1], "--confirmed-matrix-display");
        if (!matrix && !applicationTest && (argc != 2 || strcmp(argv[1], "--confirmed-empty-display"))) return 2;
        int lock = open([NSTemporaryDirectory() stringByAppendingPathComponent:@"tuka-display-probe.lock"].fileSystemRepresentation,
                        O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0600);
        if (lock < 0 || flock(lock, LOCK_EX | LOCK_NB)) return 3;
        signal(SIGINT, stop); signal(SIGTERM, stop);
        NSDictionary *before = graph(0, NULL);
        if (!before.count) { close(lock); fail("no valid baseline"); return 1; }
        fprintf(stderr, "baseline: %s\n", before.description.UTF8String);
        BOOL ok = NO;
        @try { @autoreleasepool { ok = mountOnce(before, applicationTest, matrix); } }
        @catch (NSException *exception) { fprintf(stderr, "%s\n", exception.name.UTF8String); }
        int stable = 0;
        for (int i = 0; i < 150 && stable < 10; ++i) {
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
            stable = unchanged(before, graph(0, NULL), nil) ? stable + 1 : 0;
        }
        close(lock);
        if (stable < 10) { fputs("display graph not restored; stop\n", stderr); return 4; }
        fprintf(stderr, "restored: %d consecutive samples\n", stable);
        return ok && !cancelled ? 0 : 1;
    }
}
