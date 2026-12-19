// A C interface to Signalsmith Stretch over planar float buffers.

#include "signalsmith-stretch/signalsmith-stretch.h"

#include <cstddef>

namespace {

// Planar channel pointers, read from an offset.
struct Planar {
    float *const *channels;
    int offset;
    struct Channel {
        float *data;
        float &operator[](int i) const { return data[i]; }
    };
    Channel operator[](int c) const { return {channels[c] + offset}; }
};

} // namespace

struct daw_stretch {
    signalsmith::stretch::SignalsmithStretch<float> s;
    int channels;
};

extern "C" {

daw_stretch *daw_stretch_new(int channels, float sample_rate) {
    auto *h = new daw_stretch;
    h->channels = channels;
    h->s.presetDefault(channels, sample_rate);
    return h;
}

void daw_stretch_free(daw_stretch *h) { delete h; }

void daw_stretch_reset(daw_stretch *h) { h->s.reset(); }

int daw_stretch_input_latency(const daw_stretch *h) { return h->s.inputLatency(); }

int daw_stretch_output_latency(const daw_stretch *h) { return h->s.outputLatency(); }

void daw_stretch_seek(daw_stretch *h, float *const *input, int frames, double rate) {
    h->s.seek(Planar{input, 0}, frames, rate);
}

void daw_stretch_process(daw_stretch *h, float *const *input, int in_frames, float *const *output,
                         int out_frames) {
    h->s.process(Planar{input, 0}, in_frames, Planar{output, 0}, out_frames);
}

} // extern "C"
