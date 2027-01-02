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

static id hd_attr(AXUIElementRef element, CFStringRef attribute, AXError *err_out) {
    CFTypeRef value = NULL;
    AXError err = AXUIElementCopyAttributeValue(element, attribute, &value);
    if (err_out) *err_out = err;
    return CFBridgingRelease(value);
}

static id hd_for_range(AXUIElementRef element, CFStringRef name, id range, AXError *err_out) {
    CFTypeRef value = NULL;
    AXError err = AXUIElementCopyParameterizedAttributeValue(element, name, (__bridge CFTypeRef)range, &value);
    if (err_out) *err_out = err;
    return CFBridgingRelease(value);
}

static void hd_copy_bounds_value(id box, double *bounds) {
    AXValueRef v = (__bridge AXValueRef)box;
    CGRect rect;
    if (v && CFGetTypeID(v) == AXValueGetTypeID() && AXValueGetType(v) == kAXValueCGRectType &&
        AXValueGetValue(v, kAXValueCGRectType, &rect) &&
        rect.size.width >= 2.0 && rect.size.height >= 2.0) {
        bounds[0] = rect.origin.x;
        bounds[1] = rect.origin.y;
        bounds[2] = rect.size.width;
        bounds[3] = rect.size.height;
    }
}

// 1 = ready, 0 = confirmed empty, -1 = unsupported/unavailable, -2 = denied (secure field).
// All reads refer to one element. The caller owns the returned CFString.
int hd_selection(AXUIElementRef element, CFStringRef *text, double *bounds) {
    @autoreleasepool {
        if (text) *text = NULL;
        if (bounds) {
            bounds[0] = 0.0;
            bounds[1] = 0.0;
            bounds[2] = 0.0;
            bounds[3] = 0.0;
        }
        AXUIElementSetMessagingTimeout(element, 0.15f);
        if ([hd_attr(element, kAXSubroleAttribute, NULL) isEqual:(__bridge NSString *)kAXSecureTextFieldSubrole])
            return -2;

        AXError sel_err = kAXErrorFailure;
        id raw_selected = hd_attr(element, kAXSelectedTextAttribute, &sel_err);
        NSString *selected = [raw_selected isKindOfClass:NSString.class] ? (NSString *)raw_selected : nil;

        AXError range_err = kAXErrorFailure;
        id range = hd_attr(element, kAXSelectedTextRangeAttribute, &range_err);
        CFRange r = {0, 0};
        bool has_valid_range = false;
        bool range_zero = false;
        if (range) {
            AXValueRef v = (__bridge AXValueRef)range;
            if (CFGetTypeID(v) == AXValueGetTypeID() && AXValueGetType(v) == kAXValueCFRangeType &&
                AXValueGetValue(v, kAXValueCFRangeType, &r)) {
                if (r.location >= 0 && r.length > 0 && r.length <= 200000) {
                    has_valid_range = true;
                } else if (r.location >= 0 && r.length == 0) {
                    range_zero = true;
                }
            }
        }

        if (has_valid_range && (!selected || ![selected length])) {
            id by_range = hd_for_range(element, kAXStringForRangeParameterizedAttribute, range, NULL);
            if ([by_range isKindOfClass:NSString.class] && [(NSString *)by_range length]) {
                selected = (NSString *)by_range;
            }
        }

        AXError marker_err = kAXErrorFailure;
        AXError marker_str_err = kAXErrorFailure;
        id marker_range = nil;
        if (!selected || ![selected length]) {
            marker_range = hd_attr(element, CFSTR("AXSelectedTextMarkerRange"), &marker_err);
            if (marker_range) {
                id by_marker = hd_for_range(
                    element,
                    CFSTR("AXStringForTextMarkerRange"),
                    marker_range,
                    &marker_str_err
                );
                if ([by_marker isKindOfClass:NSString.class] && [(NSString *)by_marker length]) {
                    selected = (NSString *)by_marker;
                }
            }
        }

        if (selected && [selected length]) {
            if (has_valid_range) {
                if (bounds) {
                    hd_copy_bounds_value(
                        hd_for_range(element, kAXBoundsForRangeParameterizedAttribute, range, NULL),
                        bounds
                    );
                }
                id current = hd_attr(element, kAXSelectedTextRangeAttribute, NULL);
                AXValueRef now = (__bridge AXValueRef)current;
                CFRange check;
                // Only reject if the re-read succeeded AND confirmed the range mutated under us;
                // transient IPC errors on the second read must not discard a valid selection.
                if (now && CFGetTypeID(now) == AXValueGetTypeID() &&
                    AXValueGetType(now) == kAXValueCFRangeType &&
                    AXValueGetValue(now, kAXValueCFRangeType, &check) &&
                    (check.location != r.location || check.length != r.length)) {
                    if (bounds) {
                        bounds[0] = 0.0;
                        bounds[1] = 0.0;
                        bounds[2] = 0.0;
                        bounds[3] = 0.0;
                    }
                    return 0;
                }
            } else {
                // WebKit / Safari / Chromium often return AXSelectedText without AXSelectedTextRange;
                // fetch AXSelectedTextMarkerRange to obtain accurate screen bounds for overlays.
                if (!marker_range) {
                    marker_range = hd_attr(element, CFSTR("AXSelectedTextMarkerRange"), NULL);
                }
                if (marker_range && bounds) {
                    hd_copy_bounds_value(
                        hd_for_range(element, CFSTR("AXBoundsForTextMarkerRange"), marker_range, NULL),
                        bounds
                    );
                }
            }
            if (text) *text = (__bridge_retained CFStringRef)selected;
            return 1;
        }

        if ((sel_err == kAXErrorSuccess && selected != nil) ||
            (range_err == kAXErrorSuccess && range_zero) ||
            (marker_err == kAXErrorSuccess && marker_str_err == kAXErrorSuccess)) {
            return 0;
        }
        return -1;
    }
}

// Web views and PDF readers may expose the selection on the hit-tested
// text child (or a nearby parent container) rather than the focused document.
// Only probe on a mouse gesture.
int hd_selection_at(pid_t pid, int x, int y, CFStringRef *text, double *bounds) {
    @autoreleasepool {
        if (text) *text = NULL;
        if (bounds) {
            bounds[0] = 0.0;
            bounds[1] = 0.0;
            bounds[2] = 0.0;
            bounds[3] = 0.0;
        }
        if (pid <= 0 || hd_front(NULL) != pid || !AXIsProcessTrusted()) return -1;
        AXUIElementRef hit = NULL;
        AXError err = kAXErrorFailure;
        AXUIElementRef app = AXUIElementCreateApplication(pid);
        if (app) {
            AXUIElementSetMessagingTimeout(app, 0.15f);
            err = AXUIElementCopyElementAtPosition(app, x, y, &hit);
            CFRelease(app);
        }
        if (err != kAXErrorSuccess || !hit) {
            AXUIElementRef system = AXUIElementCreateSystemWide();
            if (!system) return -1;
            AXUIElementSetMessagingTimeout(system, 0.15f);
            err = AXUIElementCopyElementAtPosition(system, x, y, &hit);
            CFRelease(system);
        }
        if (err != kAXErrorSuccess || !hit) return -1;
        pid_t owner = 0;
        int result = -1;
        if (AXUIElementGetPid(hit, &owner) == kAXErrorSuccess && owner == pid) {
            AXUIElementRef cur = hit;
            CFRetain(cur);
            for (int depth = 0; depth < 8; ++depth) {
                int r = hd_selection(cur, text, bounds);
                if (r == 1 || r == -2) {
                    result = r;
                    break;
                }
                if (r == 0 && result == -1) {
                    result = 0;
                }
                id role = hd_attr(cur, kAXRoleAttribute, NULL);
                if ([role isEqual:(__bridge NSString *)kAXWindowRole] ||
                    [role isEqual:(__bridge NSString *)kAXApplicationRole]) {
                    break;
                }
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

bool hd_write_clipboard_png(const uint8_t *bytes, size_t len) {
    @autoreleasepool {
        if (!bytes || len == 0) return false;
        NSData *data = [NSData dataWithBytes:bytes length:len];
        if (!data) return false;
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        [pb clearContents];
        return [pb setData:data forType:NSPasteboardTypePNG] ? true : false;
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
        if (bounds.size.width <= 0.5 || bounds.size.height <= 0.5) {
            // View is not laid out yet; return false so callers retry after show()/layout
            // instead of installing a 0x0 or inverted CAShapeLayer mask that hides the window.
            return false;
        }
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

// Only an explicit translate command can reach this path. Refuse confidential
// password-manager items rather than reading them; skip lazy/unmaterializable UTIs
// so Finder files, screenshots, and rich browser copies still snapshot and restore cleanly.
char *hd_copy(pid_t pid) {
    @autoreleasepool {
        if (pid <= 0 || hd_front(NULL) != pid || !AXIsProcessTrusted()) return NULL;
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        NSInteger before = pb.changeCount;
        NSArray *items = pb.pasteboardItems;
        if (!items || items.count > 64) return NULL;
        NSMutableArray *saved = [NSMutableArray array];
        NSUInteger remaining = 64 * 1024 * 1024;
        for (NSPasteboardItem *item in items) {
            NSPasteboardItem *copy = [[NSPasteboardItem alloc] init];
            if (!item.types.count) continue;
            bool any_saved = false;
            for (NSString *type in item.types) {
                if ([type localizedCaseInsensitiveContainsString:@"concealed"] ||
                    [type localizedCaseInsensitiveContainsString:@"transient"] ||
                    [type localizedCaseInsensitiveContainsString:@"AutoGenerated"] ||
                    [type localizedCaseInsensitiveContainsString:@"1password"]) {
                    return NULL;
                }
                if ([type localizedCaseInsensitiveContainsString:@"promise"]) {
                    continue;
                }
                NSData *data = [item dataForType:type];
                if (!data) {
                    continue;
                }
                if (data.length > remaining) {
                    return NULL;
                }
                if ([copy setData:data forType:type]) {
                    remaining -= data.length;
                    any_saved = true;
                }
            }
            if (any_saved) {
                [saved addObject:copy];
            }
        }
        CGEventSourceRef src = CGEventSourceCreate(kCGEventSourceStatePrivate);
        CGEventRef down = CGEventCreateKeyboardEvent(src, 8, true);
        CGEventRef up = CGEventCreateKeyboardEvent(src, 8, false);
        bool ready = down && up && pb.changeCount == before && hd_front(NULL) == pid;
        if (ready) {
            CGEventSetFlags(down, kCGEventFlagMaskCommand);
            CGEventSetFlags(up, kCGEventFlagMaskCommand);
            CGEventPostToPid(pid, down);
            [NSThread sleepForTimeInterval:0.010];
            CGEventPostToPid(pid, up);
        }
        if (down) CFRelease(down);
        if (up) CFRelease(up);
        if (src) CFRelease(src);
        if (!ready) return NULL;
        for (int i = 0; i < 20 && pb.changeCount == before; ++i)
            [NSThread sleepForTimeInterval:0.015];
        NSInteger version = pb.changeCount;
        if (version <= before) return NULL;
        NSString *text = [[pb stringForType:NSPasteboardTypeString] copy];
        [NSThread sleepForTimeInterval:0.045];
        if (pb.changeCount == version) {
            [pb clearContents];
            if (saved.count) {
                [pb writeObjects:saved];
            }
        }
        if (hd_front(NULL) != pid) return NULL;
        return text.length ? strdup(text.UTF8String) : NULL;
    }
}
