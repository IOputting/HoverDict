#include <ApplicationServices/ApplicationServices.h>

// Only the dedicated listener thread owns this run loop and its source.
// Deliver one hardware transition per wake-up, without intercepting the event.
static _Thread_local CFMachPortRef listener;
static _Thread_local CFRunLoopSourceRef listener_source;
static _Thread_local int transition;
static _Thread_local CGEventFlags modifiers;

static CGEventRef observe(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *unused) {
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        CGEventTapEnable(listener, true);
    } else if (event) {
        modifiers = CGEventGetFlags(event);
        if (type == kCGEventFlagsChanged) {
            transition = 0;
        } else {
            int code = (int)CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
            transition = (type == kCGEventKeyDown ? 1 : -1) * (code + 1);
        }
    }
    return event;
}

uint32_t hd_scroll_count(void) {
    return CGEventSourceCounterForEventType(kCGEventSourceStateCombinedSessionState, kCGEventScrollWheel);
}

void hd_stop_key_events(void) {
    if (listener_source) {
        CFRunLoopRemoveSource(CFRunLoopGetCurrent(), listener_source, kCFRunLoopDefaultMode);
        CFRelease(listener_source);
        listener_source = NULL;
    }
    if (listener) {
        CGEventTapEnable(listener, false);
        CFRelease(listener);
        listener = NULL;
    }
}

bool hd_start_key_events(void) {
    hd_stop_key_events();
    // No additional permission prompt. Keep the snapshot fallback when unavailable.
    if (!CGPreflightListenEventAccess()) return false;
    CGEventMask mask = CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp)
        | CGEventMaskBit(kCGEventFlagsChanged);
    listener = CGEventTapCreate(kCGSessionEventTap, kCGTailAppendEventTap,
        kCGEventTapOptionListenOnly, mask, observe, NULL);
    if (!listener) return false;
    listener_source = CFMachPortCreateRunLoopSource(NULL, listener, 0);
    if (!listener_source) {
        CFRelease(listener);
        listener = NULL;
        return false;
    }
    CFRunLoopAddSource(CFRunLoopGetCurrent(), listener_source, kCFRunLoopDefaultMode);
    CGEventTapEnable(listener, true);
    return true;
}

// INT32_MIN is a timer tick (mouse motion, hover holds and missed key-up recovery).
int hd_wait_key_event(CGEventFlags *flags) {
    transition = INT32_MIN;
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.016, true);
    *flags = modifiers;
    return transition;
}
