// Included once, after C2SoftAvcDec.h, in the source-built ARMv7 component.
#pragma once

#include <cstddef>
#include <cstdint>

// Rust's raw libavc hook is compiled against this ILP32 ABI, not the layout
// used by the pinned AArch64 APEX. Fail the build instead of guessing offsets.
static_assert(sizeof(void*) == 4 && sizeof(IV_API_CALL_STATUS_T) == 4);
static_assert(IVD_CMD_DELETE == 6 && IVD_CMD_VIDEO_CTL == 7 && IVD_CMD_VIDEO_DECODE == 8);
static_assert(IVD_DECODE_HEADER == 1);
static_assert(offsetof(ivd_ctl_set_config_ip_t, u4_disp_wd) == 16);
static_assert(offsetof(ivd_video_decode_ip_t, u4_ts) == 8);
static_assert(offsetof(ivd_video_decode_ip_t, u4_num_Bytes) == 12);
static_assert(offsetof(ivd_video_decode_ip_t, pv_stream_buffer) == 16);
static_assert(offsetof(ivd_video_decode_ip_t, s_out_buffer) == 20);
static_assert(offsetof(ivd_out_bufdesc_t, pu1_bufs) == 4);
static_assert(offsetof(ivd_out_bufdesc_t, u4_min_out_buf_size) == 260);
static_assert(offsetof(ivd_video_decode_op_t, u4_num_bytes_consumed) == 8);
static_assert(offsetof(ivd_video_decode_op_t, u4_pic_wd) == 12);
static_assert(offsetof(ivd_video_decode_op_t, u4_pic_ht) == 16);
static_assert(offsetof(ivd_video_decode_op_t, u4_frame_decoded_flag) == 24);
static_assert(offsetof(ivd_video_decode_op_t, u4_output_present) == 32);
static_assert(offsetof(ivd_video_decode_op_t, u4_ts) == 112);
static_assert(offsetof(ivd_video_decode_op_t, i4_reorder_depth) == 120);
static_assert(sizeof(ivd_video_decode_op_t) == 128);

struct PengudroidAvcWork {
    int64_t ptsUs;
    uint32_t index;
};
static_assert(offsetof(PengudroidAvcWork, index) == 8 && sizeof(PengudroidAvcWork) == 16);

using PengudroidAvcEntry = IV_API_CALL_STATUS_T (*)(iv_obj_t*, void*, void*);
extern "C" __attribute__((weak)) IV_API_CALL_STATUS_T __pengudroid_avc_armv7_call(
        PengudroidAvcEntry original, iv_obj_t* decoder, void* input, void* output,
        const PengudroidAvcWork* work);

extern "C" __attribute__((visibility("default"))) unsigned pengudroid_avc_armv7_bridge_v1() {
    return 1;
}

static IV_API_CALL_STATUS_T pengudroid_avc_call(iv_obj_t* decoder, void* input, void* output,
                                               const PengudroidAvcWork* work) {
    if (__pengudroid_avc_armv7_call) {
        return __pengudroid_avc_armv7_call(ih264d_api_function, decoder, input, output, work);
    }
    return ih264d_api_function(decoder, input, output);
}

// Redirect actual calls only. The generated source explicitly keeps the
// original pointer assigned to the function table in iv_obj_t::pv_fxns.
#undef ivdec_api_function
#define ivdec_api_function(decoder, input, output) \
    pengudroid_avc_call((decoder), (input), (output), nullptr)
