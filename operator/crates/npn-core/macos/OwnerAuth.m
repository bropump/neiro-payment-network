#import <Foundation/Foundation.h>
#import <LocalAuthentication/LocalAuthentication.h>
#include <stdint.h>
#include <stddef.h>
#include <string.h>

static void copy_err(NSError *error, char *buf, size_t len) {
    if (!buf || len == 0) return;
    const char *msg = error ? [[error localizedDescription] UTF8String] : "Authentication failed";
    if (!msg) msg = "Authentication failed";
    size_t n = strlen(msg);
    if (n >= len) n = len - 1;
    memcpy(buf, msg, n);
    buf[n] = '\0';
}

static int32_t map_la_error(NSError *error) {
    if (!error) return 3;
    switch (error.code) {
        case LAErrorUserCancel:
        case LAErrorSystemCancel:
        case LAErrorAppCancel:
            return 1; // Cancelled
        case LAErrorPasscodeNotSet:
        case LAErrorBiometryNotAvailable:
        case LAErrorBiometryNotEnrolled:
        case LAErrorNotInteractive:
            return 2; // Unavailable
        default:
            return 3; // Failed
    }
}

int32_t npn_mac_can_authorize_owner(char *err_buf, size_t err_len) {
    @autoreleasepool {
        LAContext *ctx = [[LAContext alloc] init];
        NSError *error = nil;
        BOOL ok = [ctx canEvaluatePolicy:LAPolicyDeviceOwnerAuthentication error:&error];
        [ctx invalidate];
        if (ok) {
            if (err_buf && err_len > 0) err_buf[0] = '\0';
            return 0;
        }
        copy_err(error, err_buf, err_len);
        return 2;
    }
}

int32_t npn_mac_authorize_owner(const char *reason_utf8, char *err_buf, size_t err_len) {
    @autoreleasepool {
        LAContext *ctx = [[LAContext alloc] init];
        ctx.touchIDAuthenticationAllowableReuseDuration = 0;

        NSError *canErr = nil;
        if (![ctx canEvaluatePolicy:LAPolicyDeviceOwnerAuthentication error:&canErr]) {
            copy_err(canErr, err_buf, err_len);
            int32_t code = map_la_error(canErr);
            [ctx invalidate];
            return code == 1 ? 1 : 2;
        }

        NSString *reason = reason_utf8
            ? [NSString stringWithUTF8String:reason_utf8]
            : @"Authenticate to access your NPN operator wallet recovery";
        if (!reason || reason.length == 0) {
            reason = @"Authenticate to access your NPN operator wallet recovery";
        }

        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block BOOL succeeded = NO;
        __block NSError *evalError = nil;

        [ctx evaluatePolicy:LAPolicyDeviceOwnerAuthentication
            localizedReason:reason
                      reply:^(BOOL success, NSError * _Nullable error) {
            succeeded = success;
            evalError = error;
            dispatch_semaphore_signal(sem);
        }];

        dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
        [ctx invalidate];

        if (succeeded) {
            if (err_buf && err_len > 0) err_buf[0] = '\0';
            return 0;
        }
        copy_err(evalError, err_buf, err_len);
        return map_la_error(evalError);
    }
}
