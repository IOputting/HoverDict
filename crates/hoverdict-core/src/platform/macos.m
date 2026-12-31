#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <QuartzCore/QuartzCore.h>

// Ownership of returned UTF-8 buffers passes to Rust (libc::free).
pid_t hd_front(char **identity) {
    @autoreleasepool {
        NSRunningApplication *app = NSWorkspace.sharedWorkspace.frontmostApplication;
        if (!app || app.terminated || app.processIdentifier <= 0) return 0;
        if (identity) {
            NSString *name = app.localizedName ?: @"";
            NSString *bundle = app.bundleIdentifier ?: @"";
            NSString *exe = app.executableURL.lastPathComponent ?: @"";
            NSString *s = [@[name, bundle, exe] componentsJoinedByString:@"\n"];
            *identity = strdup(s.UTF8String);
        }
        return app.processIdentifier;
    }
}

char *hd_apps(void) {
    @autoreleasepool {
        NSMutableArray *names = [NSMutableArray array];
        for (NSRunningApplication *app in NSWorkspace.sharedWorkspace.runningApplications) {
            if (app.activationPolicy == NSApplicationActivationPolicyRegular && app.localizedName.length)
                [names addObject:app.localizedName];
        }
        return strdup([names componentsJoinedByString:@"\n"].UTF8String);
    }
}

bool hd_display(int x, int y, int *bounds) {
    CGDirectDisplayID display;
    uint32_t count = 0;
    if (CGGetDisplaysWithPoint(CGPointMake(x, y), 1, &display, &count) != kCGErrorSuccess || !count)
        return false;
    CGRect r = CGDisplayBounds(display);
    bounds[0] = CGRectGetMinX(r);
    bounds[1] = CGRectGetMinY(r);
    bounds[2] = CGRectGetWidth(r);
    bounds[3] = CGRectGetHeight(r);
    return true;
}

static id hd_attr(AXUIElementRef element, CFStringRef attribute) {
    CFTypeRef value = NULL;
    AXUIElementCopyAttributeValue(element, attribute, &value);
    return CFBridgingRelease(value);
}

static id hd_for_range(AXUIElementRef element, CFStringRef name, id range) {
    CFTypeRef value = NULL;
    AXUIElementCopyParameterizedAttributeValue(element, name, (__bridge CFTypeRef)range, &value);
    return CFBridgingRelease(value);
}

// 1 = ready, 0 = empty / unsafe (never synthesize Copy), -1 = unsupported.
// All reads refer to one element. The caller owns the returned CFString.
int hd_selection(AXUIElementRef element, CFStringRef *text, double *bounds) {
    @autoreleasepool {
        AXUIElementSetMessagingTimeout(element, 0.15f);
        if ([hd_attr(element, kAXSubroleAttribute) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole])
            return 0;
        id range = hd_attr(element, kAXSelectedTextRangeAttribute);
        CFRange r = {0, 0};
        if (range) {
            AXValueRef v = (__bridge AXValueRef)range;
            if (CFGetTypeID(v) != AXValueGetTypeID() || AXValueGetType(v) != kAXValueCFRangeType ||
                !AXValueGetValue(v, kAXValueCFRangeType, &r) || r.location < 0 ||
                r.length <= 0 || r.length > 200000) return 0;
        }
        NSString *selected = hd_attr(element, kAXSelectedTextAttribute);
        if (range && (![selected isKindOfClass:NSString.class] || ![selected length]))
            selected = hd_for_range(element, kAXStringForRangeParameterizedAttribute, range);
        if (![selected isKindOfClass:NSString.class]) return -1;
        if (![selected length]) return 0;
        if (range) {
            id box = hd_for_range(element, kAXBoundsForRangeParameterizedAttribute, range);
            AXValueRef v = (__bridge AXValueRef)box;
            CGRect rect;
            if (v && CFGetTypeID(v) == AXValueGetTypeID() && AXValueGetType(v) == kAXValueCGRectType &&
                AXValueGetValue(v, kAXValueCGRectType, &rect)) {
                bounds[0] = rect.origin.x; bounds[1] = rect.origin.y;
                bounds[2] = rect.size.width; bounds[3] = rect.size.height;
            }
            id current = hd_attr(element, kAXSelectedTextRangeAttribute);
            AXValueRef now = (__bridge AXValueRef)current;
            CFRange check;
            if (!now || CFGetTypeID(now) != AXValueGetTypeID() ||
                AXValueGetType(now) != kAXValueCFRangeType ||
                !AXValueGetValue(now, kAXValueCFRangeType, &check) ||
                check.location != r.location || check.length != r.length) return 0;
        }
        *text = (__bridge_retained CFStringRef)selected;
        return 1;
    }
}

// Web views and PDF readers may expose the selection on the hit-tested
// text child (or a nearby parent container) rather than the focused document.
// Only probe on a mouse gesture.
int hd_selection_at(pid_t pid, int x, int y, CFStringRef *text, double *bounds) {
    @autoreleasepool {
        if (pid <= 0 || hd_front(NULL) != pid || !AXIsProcessTrusted()) return 0;
        AXUIElementRef system = AXUIElementCreateSystemWide();
        if (!system) return 0;
        AXUIElementRef hit = NULL;
        AXError err = AXUIElementCopyElementAtPosition(system, x, y, &hit);
        CFRelease(system);
        if (err != kAXErrorSuccess || !hit) return 0;
        pid_t owner = 0;
        int result = 0;
        if (AXUIElementGetPid(hit, &owner) == kAXErrorSuccess && owner == pid) {
            AXUIElementRef cur = hit;
            CFRetain(cur);
            for (int depth = 0; depth < 3; ++depth) {
                result = hd_selection(cur, text, bounds);
                if (result == 1) break;
                CFTypeRef parent = NULL;
                if (AXUIElementCopyAttributeValue(cur, kAXParentAttribute, &parent) != kAXErrorSuccess || !parent) {
                    break;
                }
                CFRelease(cur);
                cur = (AXUIElementRef)parent;
            }
            CFRelease(cur);
        }
        CFRelease(hit);
        return result;
    }
}

bool hd_enable_ax_manual(pid_t pid) {
    @autoreleasepool {
        if (pid <= 0 || !AXIsProcessTrusted()) return false;
        AXUIElementRef app = AXUIElementCreateApplication(pid);
        if (!app) return false;
        AXUIElementSetMessagingTimeout(app, 0.1f);
        // Electron / VS Code / Obsidian check AXManualAccessibility;
        // Chrome / Edge / Arc / Safari WebKit check AXEnhancedUserInterface.
        AXError e1 = AXUIElementSetAttributeValue(app, CFSTR("AXManualAccessibility"), kCFBooleanTrue);
        AXError e2 = AXUIElementSetAttributeValue(app, CFSTR("AXEnhancedUserInterface"), kCFBooleanTrue);
        CFRelease(app);
        return e1 == kAXErrorSuccess || e2 == kAXErrorSuccess;
    }
}

void hd_macos_set_accessory_policy(void) {
    @autoreleasepool {
        // Accessory activation policy allows floating popups and overlays to appear
        // directly over macOS native Fullscreen Spaces without switching Spaces.
        [NSApplication.sharedApplication setActivationPolicy:NSApplicationActivationPolicyAccessory];
    }
}

bool hd_write_clipboard(const char *utf8) {
    @autoreleasepool {
        if (!utf8) return false;
        NSString *s = [NSString stringWithUTF8String:utf8];
        if (!s) return false;
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        [pb clearContents];
        return [pb setString:s forType:NSPasteboardTypeString] ? true : false;
    }
}

void hd_macos_configure_popup(void *ns_view, bool is_overlay) {
    @autoreleasepool {
        if (!ns_view) return;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return;
        win.opaque = NO;
        win.backgroundColor = NSColor.clearColor;
        win.hasShadow = NO;
        win.hidesOnDeactivate = NO;
        win.animationBehavior = NSWindowAnimationBehaviorNone;
        win.level = is_overlay ? NSPopUpMenuWindowLevel : NSStatusWindowLevel;
        win.collectionBehavior =
            (NSWindowCollectionBehaviorCanJoinAllSpaces |
             NSWindowCollectionBehaviorFullScreenAuxiliary |
             NSWindowCollectionBehaviorStationary |
             NSWindowCollectionBehaviorIgnoresCycle);
        view.wantsLayer = YES;
        if (view.layer) {
            view.layer.opaque = NO;
            view.layer.backgroundColor = CGColorGetConstantColor(kCGColorClear);
            if (is_overlay && !view.layer.mask) {
                // Keep newly mapped overlay invisible until CAShapeLayer mask is installed.
                win.alphaValue = 0.0;
            }
        }
        [win invalidateShadow];
    }
}

void hd_macos_configure_mini(void *ns_view) {
    @autoreleasepool {
        if (!ns_view) return;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return;
        win.collectionBehavior =
            (NSWindowCollectionBehaviorMoveToActiveSpace |
             NSWindowCollectionBehaviorFullScreenAuxiliary);
    }
}

void hd_macos_order_front_regardless(void *ns_view) {
    @autoreleasepool {
        if (!ns_view) return;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return;
        [win orderFrontRegardless];
    }
}

void hd_macos_set_window_alpha(void *ns_view, double alpha) {
    @autoreleasepool {
        if (!ns_view) return;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return;
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        win.alphaValue = (CGFloat)alpha;
        [CATransaction commit];
    }
}

void hd_macos_hide_window_immediately(void *ns_view) {
    @autoreleasepool {
        if (!ns_view) return;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return;
        win.animationBehavior = NSWindowAnimationBehaviorNone;
        win.alphaValue = 0.0;
        [win orderOut:nil];
    }
}

bool hd_macos_apply_overlay_region(void *ns_view, const double *rects, int count) {
    @autoreleasepool {
        if (!ns_view) return false;
        NSView *view = (__bridge NSView *)ns_view;
        NSWindow *win = view.window;
        if (!win) return false;
        win.opaque = NO;
        win.backgroundColor = NSColor.clearColor;
        win.hasShadow = NO;
        view.wantsLayer = YES;
        CALayer *layer = view.layer;
        if (!layer) return false;
        layer.opaque = NO;
        layer.backgroundColor = CGColorGetConstantColor(kCGColorClear);

        CGRect bounds = view.bounds;
        BOOL flipped = view.isFlipped;
        CGMutablePathRef path = CGPathCreateMutable();
        if (rects && count > 0) {
            for (int i = 0; i < count; ++i) {
                double lx = rects[i * 5 + 0];
                double ly = rects[i * 5 + 1];
                double lw = rects[i * 5 + 2];
                double lh = rects[i * 5 + 3];
                double lr = rects[i * 5 + 4];
                if (lw <= 0.5 || lh <= 0.5) continue;
                double vy = flipped ? ly : (bounds.size.height - ly - lh);
                CGRect r = CGRectMake(lx, vy, lw, lh);
                double rad = lr;
                if (rad > lw * 0.5) rad = lw * 0.5;
                if (rad > lh * 0.5) rad = lh * 0.5;
                if (rad >= 0.5) {
                    CGPathAddRoundedRect(path, NULL, r, rad, rad);
                } else {
                    CGPathAddRect(path, NULL, r);
                }
            }
        }
        CAShapeLayer *mask = [CAShapeLayer layer];
        mask.frame = bounds;
        mask.path = path;
        CGPathRelease(path);
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        layer.mask = mask;
        [CATransaction commit];
        return true;
    }
}

// Only an explicit translate command can reach this path. Refuse promised,
// confidential or oversized data rather than restoring a partial pasteboard.
char *hd_copy(pid_t pid) {
    @autoreleasepool {
        if (pid <= 0 || hd_front(NULL) != pid || !AXIsProcessTrusted()) return NULL;
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        NSInteger before = pb.changeCount;
        NSArray *items = pb.pasteboardItems;
        if (!items || items.count > 64) return NULL;
        NSMutableArray *saved = [NSMutableArray array];
        NSUInteger remaining = 16 * 1024 * 1024;
        for (NSPasteboardItem *item in items) {
            NSPasteboardItem *copy = [[NSPasteboardItem alloc] init];
            if (!item.types.count) return NULL;
            for (NSString *type in item.types) {
                if ([type localizedCaseInsensitiveContainsString:@"promise"] ||
                    [type localizedCaseInsensitiveContainsString:@"concealed"]) return NULL;
                NSData *data = [item dataForType:type];
                if (!data || data.length > remaining || ![copy setData:data forType:type]) return NULL;
                remaining -= data.length;
            }
            [saved addObject:copy];
        }
        CGEventRef down = CGEventCreateKeyboardEvent(NULL, 8, true);
        CGEventRef up = CGEventCreateKeyboardEvent(NULL, 8, false);
        bool ready = down && up && pb.changeCount == before && hd_front(NULL) == pid;
        if (ready) {
            CGEventSetFlags(down, kCGEventFlagMaskCommand);
            CGEventSetFlags(up, kCGEventFlagMaskCommand);
            CGEventPostToPid(pid, down);
            CGEventPostToPid(pid, up);
        }
        if (down) CFRelease(down);
        if (up) CFRelease(up);
        if (!ready) return NULL;
        for (int i = 0; i < 20 && pb.changeCount == before; ++i)
            [NSThread sleepForTimeInterval:0.015];
        NSInteger version = pb.changeCount;
        if (version != before + 1 || hd_front(NULL) != pid) return NULL;
        NSString *text = [[pb stringForType:NSPasteboardTypeString] copy];
        [NSThread sleepForTimeInterval:0.045];
        if (hd_front(NULL) != pid || pb.changeCount != version) return NULL;
        [pb clearContents];
        if (saved.count && ![pb writeObjects:saved]) return NULL;
        return text.length ? strdup(text.UTF8String) : NULL;
    }
}
