// From BHCapture: after switching the activation policy back to Regular (Dock icon shown again),
// macOS draws the app's menus but they do not open until the app is re-activated. Bouncing the
// activation through the Dock fixes it.
#import <AppKit/AppKit.h>

void phdeskai_refresh_menu_bar(void) {
    NSRunningApplication *dock =
        [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.dock"].firstObject;
    if (!dock) { [NSApp activateIgnoringOtherApps:YES]; return; }
    [dock activateWithOptions:0];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 80 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
        [NSApp activateIgnoringOtherApps:YES];
        [[NSRunningApplication currentApplication] activateWithOptions:NSApplicationActivateAllWindows];
    });
}
