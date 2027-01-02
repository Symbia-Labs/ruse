// Opens the installed Plugin Host in the system's Audio Unit process, where Logic runs it, and
// keeps it there until this program's input closes. No audio device is opened.
//
//   clang -fobjc-arc -framework AudioToolbox -framework Foundation hosted.m -o hosted
#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>

int main(void) {
    AudioComponentDescription d = {'aufx', 'Phst', 'Symb', 0, 0};
    AudioComponent c = AudioComponentFindNext(NULL, &d);
    if (!c) {
        fprintf(stderr, "Plugin Host isn't installed\n");
        return 1;
    }
    AudioComponentInstantiate(c, kAudioComponentInstantiation_LoadOutOfProcess, ^(AudioComponentInstance unit, OSStatus status) {
        if (status == noErr) status = AudioUnitInitialize(unit);
        printf("opened %d\n", (int)status);
        fflush(stdout);
        if (status != noErr) exit(1);
    });
    [[NSFileHandle fileHandleWithStandardInput] waitForDataInBackgroundAndNotify];
    [[NSNotificationCenter defaultCenter] addObserverForName:NSFileHandleDataAvailableNotification object:nil queue:nil usingBlock:^(NSNotification *n) { exit(0); }];
    [[NSRunLoop mainRunLoop] run];
    return 0;
}
