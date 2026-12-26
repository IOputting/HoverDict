#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>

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
