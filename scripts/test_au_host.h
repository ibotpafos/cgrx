#import <AppKit/AppKit.h>
#import <AudioToolbox/AUCocoaUIView.h>

static inline NSView *CGRXEditor(id factory, AudioUnit unit) {
    if (![factory respondsToSelector:@selector(uiViewForAudioUnit:withSize:)]) return nil;
    return [(id<AUCocoaUIBase>)factory uiViewForAudioUnit:unit withSize:NSZeroSize];
}
