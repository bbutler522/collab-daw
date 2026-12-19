// VST3 hosting for collab-daw-plugin-host, behind a flat C API.
//
// Built by build.rs against Steinberg's VST3 SDK (MIT). The Rust side is
// src/vst3.rs; keep the structs below in sync with it.
//
// Threads: everything is main thread except cdaw_vst3_process,
// cdaw_vst3_flush and cdaw_vst3_stop_processing, which run on the host's
// audio thread. Parameter changes cross between the two through the SDK's
// lock-free ParameterChangeTransfer rings.

#include "public.sdk/source/vst/hosting/eventlist.h"
#include "public.sdk/source/vst/hosting/hostclasses.h"
#include "public.sdk/source/vst/hosting/module.h"
#include "public.sdk/source/vst/hosting/parameterchanges.h"
#include "public.sdk/source/vst/utility/stringconvert.h"
#include "pluginterfaces/base/funknownimpl.h"
#include "pluginterfaces/base/ibstream.h"
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/vst/ivstaudioprocessor.h"
#include "pluginterfaces/vst/ivstcomponent.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"
#include "pluginterfaces/vst/ivstevents.h"
#include "pluginterfaces/vst/ivstmessage.h"
#include "pluginterfaces/vst/ivstprocesscontext.h"

#include <cstdlib>
#include <cstring>
#include <deque>
#include <mutex>
#include <string>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

// Defined in the SDK's pluginview.cpp, which we don't otherwise need.
namespace Steinberg {
DEF_CLASS_IID(IPlugFrame)
}

namespace {

constexpr int kMaxParamChanges = 1024;

char* dup_string(const std::string& s) {
    char* out = static_cast<char*>(std::malloc(s.size() + 1));
    std::memcpy(out, s.c_str(), s.size() + 1);
    return out;
}

void set_error(char** error, const std::string& msg) {
    if (error)
        *error = dup_string(msg);
}

std::string json_escape(const std::string& s) {
    std::string out;
    for (char c : s) {
        switch (c) {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\n': out += "\\n"; break;
        case '\t': out += "\\t"; break;
        default:
            if (static_cast<unsigned char>(c) < 0x20) {
                char buf[8];
                std::snprintf(buf, sizeof buf, "\\u%04x", c);
                out += buf;
            } else {
                out += c;
            }
        }
    }
    return out;
}

// The class id as 32 hex digits of its four 32-bit words. Unlike the raw
// TUID bytes, this is the same on Windows (COM byte order) and macOS, so a
// project saved on one finds the plugin on the other.
std::string class_id_string(const TUID tuid) {
    char8 buf[64] = {};
    FUID::fromTUID(tuid).toString(buf);
    return buf;
}

void copy_str(char* dst, size_t cap, const std::string& s) {
    std::snprintf(dst, cap, "%s", s.c_str());
}

std::string utf8(const String128 s) { return VST3::StringConvert::convert(s); }

// --------------------------------------------------------------- streams

class MemStream : public U::Implements<U::Directly<IBStream>> {
public:
    std::vector<uint8_t> data;
    int64 pos = 0;

    tresult PLUGIN_API read(void* buffer, int32 numBytes, int32* numBytesRead) override {
        int64 n = std::max<int64>(0, std::min<int64>(numBytes, int64(data.size()) - pos));
        if (n > 0)
            std::memcpy(buffer, data.data() + pos, size_t(n));
        pos += n;
        if (numBytesRead)
            *numBytesRead = int32(n);
        return kResultOk;
    }
    tresult PLUGIN_API write(void* buffer, int32 numBytes, int32* numBytesWritten) override {
        if (numBytes < 0)
            return kInvalidArgument;
        if (pos + numBytes > int64(data.size()))
            data.resize(size_t(pos + numBytes));
        std::memcpy(data.data() + pos, buffer, size_t(numBytes));
        pos += numBytes;
        if (numBytesWritten)
            *numBytesWritten = numBytes;
        return kResultOk;
    }
    tresult PLUGIN_API seek(int64 offset, int32 mode, int64* result) override {
        int64 base = mode == kIBSeekSet ? 0 : mode == kIBSeekCur ? pos : int64(data.size());
        int64 next = base + offset;
        if (next < 0)
            return kInvalidArgument;
        pos = next;
        if (result)
            *result = pos;
        return kResultOk;
    }
    tresult PLUGIN_API tell(int64* result) override {
        if (result)
            *result = pos;
        return kResultOk;
    }
};

} // namespace

// What Rust reads (src/vst3.rs).
extern "C" {
struct cdaw_vst3_info_t {
    uint32_t latency;
    uint32_t input_channels;
    uint32_t output_channels;
    int accepts_notes;
    int has_editor;
    char name[256];
};
struct cdaw_vst3_param_t {
    uint32_t id;
    char name[256];
    char module[256];
    double default_normalized;
    double value_normalized;
    int32_t step_count;
    int32_t flags;
};
struct cdaw_vst3_event_t {
    int32_t offset;
    int32_t kind; // 0 note on, 1 note off, 2 all notes off, 3 parameter value
    int32_t channel;
    int32_t key;
    float velocity;
    uint32_t param;
    double value; // normalized
};
struct cdaw_vst3_transport_t {
    int playing;
    int64_t frame;
    double tempo;
    double beats;
    double bar_start_beats;
    int num;
    int den;
};
struct cdaw_vst3_out_t {
    int kind; // see OUT_* in src/vst3.rs
    uint32_t id;
    double value;
    int width;
    int height;
};
}

enum OutKind { kOutParam = 0, kOutGestureBegin, kOutGestureEnd, kOutDirty, kOutLatency, kOutResize, kOutParamsChanged };

struct cdaw_vst3;

namespace {

class Handler : public U::Implements<U::Directly<IComponentHandler, IComponentHandler2>> {
public:
    cdaw_vst3* owner = nullptr;
    tresult PLUGIN_API beginEdit(ParamID id) override;
    tresult PLUGIN_API performEdit(ParamID id, ParamValue value) override;
    tresult PLUGIN_API endEdit(ParamID id) override;
    tresult PLUGIN_API restartComponent(int32 flags) override;
    tresult PLUGIN_API setDirty(TBool state) override;
    tresult PLUGIN_API requestOpenEditor(FIDString) override { return kNotImplemented; }
    tresult PLUGIN_API startGroupEdit() override { return kResultOk; }
    tresult PLUGIN_API finishGroupEdit() override { return kResultOk; }
};

class Frame : public U::Implements<U::Directly<IPlugFrame>> {
public:
    cdaw_vst3* owner = nullptr;
    tresult PLUGIN_API resizeView(IPlugView* view, ViewRect* newSize) override;
};

struct Bus {
    std::vector<std::vector<float>> channels;
    std::vector<float*> ptrs;
    AudioBusBuffers buffers;
};

void make_bus(Bus& bus, int32 channels, int max_block) {
    bus.channels.assign(size_t(std::max(channels, 0)), std::vector<float>(size_t(max_block), 0.f));
    bus.ptrs.clear();
    for (auto& c : bus.channels)
        bus.ptrs.push_back(c.data());
    bus.buffers.numChannels = channels;
    bus.buffers.silenceFlags = 0;
    bus.buffers.channelBuffers32 = bus.ptrs.empty() ? nullptr : bus.ptrs.data();
}

} // namespace

struct cdaw_vst3 {
    VST3::Hosting::Module::Ptr module;
    IPtr<HostApplication> host_app;
    IPtr<IComponent> component;
    IPtr<IAudioProcessor> processor;
    IPtr<IEditController> controller;
    IPtr<IConnectionPoint> component_cp, controller_cp;
    IPtr<Handler> handler;
    IPtr<Frame> frame;
    IPtr<IPlugView> view;
    bool separate_controller = false;
    bool active = false;
    bool processing = false;
    double sample_rate = 48000;
    int max_block = 2048;
    std::string name;
    uint32_t latency = 0;

    std::vector<Bus> inputs, outputs;
    bool has_event_input = false;

    // Main → audio parameter changes, and audio → main output changes.
    ParameterChangeTransfer to_audio{kMaxParamChanges};
    ParameterChangeTransfer from_audio{kMaxParamChanges};
    ParameterChanges in_changes{kMaxParamChanges};
    ParameterChanges out_changes{kMaxParamChanges};
    EventList events{2048};
    ProcessContext context{};
    int64 continuous = 0;

    std::mutex out_mutex;
    std::deque<cdaw_vst3_out_t> out;

    void push_out(const cdaw_vst3_out_t& e) {
        std::lock_guard<std::mutex> lock(out_mutex);
        if (out.size() < 8192)
            out.push_back(e);
    }
};

namespace {

tresult PLUGIN_API Handler::beginEdit(ParamID id) {
    owner->push_out({kOutGestureBegin, id, 0, 0, 0});
    return kResultOk;
}
tresult PLUGIN_API Handler::performEdit(ParamID id, ParamValue value) {
    // A control moved in the editor: the processor needs it too.
    owner->to_audio.addChange(id, value, 0);
    owner->push_out({kOutParam, id, value, 0, 0});
    return kResultOk;
}
tresult PLUGIN_API Handler::endEdit(ParamID id) {
    owner->push_out({kOutGestureEnd, id, 0, 0, 0});
    return kResultOk;
}
tresult PLUGIN_API Handler::restartComponent(int32 flags) {
    if (flags & kLatencyChanged) {
        owner->latency = owner->processor ? owner->processor->getLatencySamples() : 0;
        owner->push_out({kOutLatency, 0, double(owner->latency), 0, 0});
    }
    if (flags & (kParamValuesChanged | kParamTitlesChanged))
        owner->push_out({kOutParamsChanged, 0, 0, 0, 0});
    return kResultOk;
}
tresult PLUGIN_API Handler::setDirty(TBool state) {
    if (state)
        owner->push_out({kOutDirty, 0, 0, 0, 0});
    return kResultOk;
}
tresult PLUGIN_API Frame::resizeView(IPlugView*, ViewRect* r) {
    if (!r)
        return kInvalidArgument;
    owner->push_out({kOutResize, 0, 0, r->getWidth(), r->getHeight()});
    return kResultTrue;
}

bool is_instrument(const VST3::Hosting::ClassInfo& ci) {
    for (auto& s : ci.subCategories())
        if (s == "Instrument" || s.rfind("Instrument|", 0) == 0)
            return true;
    return false;
}

void setup_buses(cdaw_vst3* h) {
    auto& comp = h->component;
    auto& proc = h->processor;
    int32 n_in = comp->getBusCount(kAudio, kInput);
    int32 n_out = comp->getBusCount(kAudio, kOutput);
    // Ask for stereo on the main buses; keep what the plugin has elsewhere.
    std::vector<SpeakerArrangement> in_arr(static_cast<size_t>(n_in));
    std::vector<SpeakerArrangement> out_arr(static_cast<size_t>(n_out));
    for (int32 i = 0; i < n_in; ++i)
        proc->getBusArrangement(kInput, i, in_arr[size_t(i)]);
    for (int32 i = 0; i < n_out; ++i)
        proc->getBusArrangement(kOutput, i, out_arr[size_t(i)]);
    if (n_in > 0)
        in_arr[0] = SpeakerArr::kStereo;
    if (n_out > 0)
        out_arr[0] = SpeakerArr::kStereo;
    if (n_in + n_out > 0)
        proc->setBusArrangements(in_arr.data(), n_in, out_arr.data(), n_out);
    if (n_in > 0)
        comp->activateBus(kAudio, kInput, 0, true);
    if (n_out > 0)
        comp->activateBus(kAudio, kOutput, 0, true);
    h->has_event_input = comp->getBusCount(kEvent, kInput) > 0;
    if (h->has_event_input)
        comp->activateBus(kEvent, kInput, 0, true);

    h->inputs.assign(size_t(n_in), Bus{});
    h->outputs.assign(size_t(n_out), Bus{});
    for (int32 i = 0; i < n_in; ++i) {
        BusInfo info{};
        comp->getBusInfo(kAudio, kInput, i, info);
        make_bus(h->inputs[size_t(i)], info.channelCount, h->max_block);
    }
    for (int32 i = 0; i < n_out; ++i) {
        BusInfo info{};
        comp->getBusInfo(kAudio, kOutput, i, info);
        make_bus(h->outputs[size_t(i)], info.channelCount, h->max_block);
    }
}

void sync_controller_from_component(cdaw_vst3* h) {
    if (!h->separate_controller)
        return;
    IPtr<MemStream> s = owned(new MemStream);
    if (h->component->getState(s) == kResultOk) {
        s->pos = 0;
        h->controller->setComponentState(s);
    }
}

} // namespace

extern "C" {

void cdaw_vst3_free_string(char* s) { std::free(s); }
void cdaw_vst3_free_data(uint8_t* d) { std::free(d); }

char* cdaw_vst3_scan(const char* path, char** error) {
    std::string err;
    auto module = VST3::Hosting::Module::create(path, err);
    if (!module) {
        set_error(error, err.empty() ? "not a VST3 plugin" : err);
        return nullptr;
    }
    auto factory = module->getFactory();
    std::string vendor = factory.info().vendor();
    std::string json = "[";
    bool first = true;
    for (auto& ci : factory.classInfos()) {
        if (ci.category() != kVstAudioEffectClass)
            continue;
        if (!first)
            json += ",";
        first = false;
        std::string features = "[";
        bool ffirst = true;
        for (auto& s : ci.subCategories()) {
            features += (ffirst ? "\"" : ",\"") + json_escape(s) + "\"";
            ffirst = false;
        }
        features += "]";
        json += "{\"format\":\"vst3\",\"id\":\"" + class_id_string(ci.ID().data()) + "\",\"name\":\"" +
                json_escape(ci.name()) + "\",\"vendor\":\"" +
                json_escape(ci.vendor().empty() ? vendor : ci.vendor()) + "\",\"version\":\"" +
                json_escape(ci.version()) + "\",\"path\":\"\",\"instrument\":" +
                (is_instrument(ci) ? "true" : "false") + ",\"features\":" + features + "}";
    }
    json += "]";
    return dup_string(json);
}

cdaw_vst3* cdaw_vst3_load(const char* path, const char* class_id, double sample_rate, int max_block,
                          char** error) {
    std::string err;
    auto module = VST3::Hosting::Module::create(path, err);
    if (!module) {
        set_error(error, err.empty() ? "not a VST3 plugin" : err);
        return nullptr;
    }
    FUID fuid;
    if (!fuid.fromString(class_id)) {
        set_error(error, "bad VST3 class id");
        return nullptr;
    }
    auto factory = module->getFactory();
    VST3::UID uid = VST3::UID::fromTUID(fuid.toTUID());
    std::string name;
    for (auto& ci : factory.classInfos())
        if (ci.ID() == uid)
            name = ci.name();

    auto h = new cdaw_vst3;
    h->module = module;
    h->sample_rate = sample_rate;
    h->max_block = max_block;
    h->name = name;
    h->host_app = owned(new HostApplication);
    h->handler = owned(new Handler);
    h->handler->owner = h;
    h->frame = owned(new Frame);
    h->frame->owner = h;

    auto fail = [&](const std::string& msg) -> cdaw_vst3* {
        set_error(error, msg);
        if (h->component)
            h->component->terminate();
        delete h;
        return nullptr;
    };

    h->component = factory.createInstance<IComponent>(uid);
    if (!h->component)
        return fail("this file has no plugin with that id");
    if (h->component->initialize(h->host_app) != kResultOk)
        return fail("the plugin failed to initialize");
    h->processor = U::cast<IAudioProcessor>(h->component);
    if (!h->processor)
        return fail("the plugin has no audio processor");

    TUID ctrl_cid;
    if (h->component->getControllerClassId(ctrl_cid) == kResultOk && FUID::fromTUID(ctrl_cid).isValid()) {
        h->controller = factory.createInstance<IEditController>(VST3::UID::fromTUID(ctrl_cid));
        if (h->controller) {
            if (h->controller->initialize(h->host_app) != kResultOk)
                h->controller = nullptr;
            else
                h->separate_controller = true;
        }
    }
    if (!h->controller)
        h->controller = U::cast<IEditController>(h->component);
    if (h->controller) {
        h->controller->setComponentHandler(h->handler);
        if (h->separate_controller) {
            h->component_cp = U::cast<IConnectionPoint>(h->component);
            h->controller_cp = U::cast<IConnectionPoint>(h->controller);
            if (h->component_cp && h->controller_cp) {
                h->component_cp->connect(h->controller_cp);
                h->controller_cp->connect(h->component_cp);
            }
        }
        sync_controller_from_component(h);
    }

    if (h->processor->canProcessSampleSize(kSample32) != kResultTrue)
        return fail("the plugin can't process 32-bit audio");
    setup_buses(h);
    ProcessSetup setup{kRealtime, kSample32, max_block, sample_rate};
    if (h->processor->setupProcessing(setup) != kResultOk)
        return fail("the plugin refused the sample rate or block size");
    if (h->component->setActive(true) != kResultOk)
        return fail("the plugin refused to activate");
    h->active = true;
    h->latency = h->processor->getLatencySamples();
    return h;
}

void cdaw_vst3_info(cdaw_vst3* h, cdaw_vst3_info_t* out) {
    out->latency = h->latency;
    out->input_channels = h->inputs.empty() ? 0 : uint32_t(h->inputs[0].buffers.numChannels);
    out->output_channels = h->outputs.empty() ? 0 : uint32_t(h->outputs[0].buffers.numChannels);
    out->accepts_notes = h->has_event_input ? 1 : 0;
    out->has_editor = 0;
    if (h->controller) {
        // Asking for the view is the only way to know; release it at once.
        IPtr<IPlugView> v = owned(h->controller->createView(ViewType::kEditor));
        out->has_editor = v ? 1 : 0;
    }
    copy_str(out->name, sizeof out->name, h->name);
}

int cdaw_vst3_param_count(cdaw_vst3* h) { return h->controller ? h->controller->getParameterCount() : 0; }

int cdaw_vst3_param_info(cdaw_vst3* h, int index, cdaw_vst3_param_t* out) {
    if (!h->controller)
        return 0;
    ParameterInfo info{};
    if (h->controller->getParameterInfo(index, info) != kResultOk)
        return 0;
    out->id = info.id;
    copy_str(out->name, sizeof out->name, utf8(info.title));
    copy_str(out->module, sizeof out->module, "");
    out->default_normalized = info.defaultNormalizedValue;
    out->value_normalized = h->controller->getParamNormalized(info.id);
    out->step_count = info.stepCount;
    out->flags = info.flags;
    return 1;
}

void cdaw_vst3_set_param(cdaw_vst3* h, uint32_t id, double value) {
    if (h->controller)
        h->controller->setParamNormalized(id, value);
    h->to_audio.addChange(id, value, 0);
}

// State is the component's then the controller's, each with its length:
// "CDV3" | u64 n | component bytes | u64 m | controller bytes.
int cdaw_vst3_save_state(cdaw_vst3* h, uint8_t** data, size_t* len) {
    IPtr<MemStream> comp = owned(new MemStream);
    IPtr<MemStream> ctrl = owned(new MemStream);
    if (h->component->getState(comp) != kResultOk)
        return 0;
    if (h->separate_controller && h->controller)
        h->controller->getState(ctrl);
    size_t total = 4 + 8 + comp->data.size() + 8 + ctrl->data.size();
    uint8_t* out = static_cast<uint8_t*>(std::malloc(total));
    size_t off = 0;
    std::memcpy(out, "CDV3", 4);
    off += 4;
    uint64_t n = comp->data.size();
    std::memcpy(out + off, &n, 8);
    off += 8;
    if (n)
        std::memcpy(out + off, comp->data.data(), n);
    off += n;
    uint64_t m = ctrl->data.size();
    std::memcpy(out + off, &m, 8);
    off += 8;
    if (m)
        std::memcpy(out + off, ctrl->data.data(), m);
    *data = out;
    *len = total;
    return 1;
}

int cdaw_vst3_load_state(cdaw_vst3* h, const uint8_t* data, size_t len) {
    if (len < 12 || std::memcmp(data, "CDV3", 4) != 0)
        return 0;
    uint64_t n, m = 0;
    std::memcpy(&n, data + 4, 8);
    if (12 + n > len)
        return 0;
    IPtr<MemStream> comp = owned(new MemStream);
    comp->data.assign(data + 12, data + 12 + n);
    if (h->component->setState(comp) != kResultOk)
        return 0;
    if (h->separate_controller && h->controller) {
        comp->pos = 0;
        h->controller->setComponentState(comp);
        if (12 + n + 8 <= len) {
            std::memcpy(&m, data + 12 + n, 8);
            if (m > 0 && 12 + n + 8 + m <= len) {
                IPtr<MemStream> ctrl = owned(new MemStream);
                ctrl->data.assign(data + 20 + n, data + 20 + n + m);
                h->controller->setState(ctrl);
            }
        }
    }
    return 1;
}

void cdaw_vst3_process(cdaw_vst3* h, const float* in_l, const float* in_r, float* out_l, float* out_r,
                       int frames, const cdaw_vst3_event_t* evs, int n_events,
                       const cdaw_vst3_transport_t* t, int offline) {
    frames = std::min(frames, h->max_block);
    if (!h->processing) {
        h->processor->setProcessing(true);
        h->processing = true;
    }
    h->in_changes.clearQueue();
    h->to_audio.transferChangesTo(h->in_changes);
    h->out_changes.clearQueue();
    h->events.clear();
    for (int i = 0; i < n_events; ++i) {
        const auto& e = evs[i];
        Event ev{};
        ev.busIndex = 0;
        ev.sampleOffset = std::max(0, std::min(e.offset, frames - 1));
        if (e.kind == 0) {
            ev.type = Event::kNoteOnEvent;
            ev.noteOn.channel = int16(e.channel);
            ev.noteOn.pitch = int16(e.key);
            ev.noteOn.velocity = e.velocity;
            ev.noteOn.noteId = -1;
            h->events.addEvent(ev);
        } else if (e.kind == 1) {
            ev.type = Event::kNoteOffEvent;
            ev.noteOff.channel = int16(e.channel);
            ev.noteOff.pitch = int16(e.key);
            ev.noteOff.velocity = 0;
            ev.noteOff.noteId = -1;
            h->events.addEvent(ev);
        } else if (e.kind == 3) {
            // Automation: a point in this block's parameter changes.
            int32 queue_index = 0;
            if (IParamValueQueue* q = h->in_changes.addParameterData(ParamID(e.param), queue_index)) {
                int32 point_index = 0;
                q->addPoint(ev.sampleOffset, e.value, point_index);
            }
        } else {
            // VST3 has no "all notes off" event: release every key.
            for (int16 key = 0; key < 128; ++key) {
                ev.type = Event::kNoteOffEvent;
                ev.noteOff.channel = 0;
                ev.noteOff.pitch = key;
                ev.noteOff.velocity = 0;
                ev.noteOff.noteId = -1;
                h->events.addEvent(ev);
            }
        }
    }

    for (size_t b = 0; b < h->inputs.size(); ++b) {
        auto& bus = h->inputs[b];
        size_t n = bus.channels.size();
        for (size_t c = 0; c < n; ++c) {
            float* dst = bus.channels[c].data();
            if (b != 0) {
                std::memset(dst, 0, sizeof(float) * size_t(frames));
            } else if (n == 1) {
                for (int k = 0; k < frames; ++k)
                    dst[k] = 0.5f * (in_l[k] + in_r[k]);
            } else if (c < 2) {
                std::memcpy(dst, c == 0 ? in_l : in_r, sizeof(float) * size_t(frames));
            } else {
                std::memset(dst, 0, sizeof(float) * size_t(frames));
            }
        }
    }
    for (auto& bus : h->outputs)
        for (auto& c : bus.channels)
            std::memset(c.data(), 0, sizeof(float) * size_t(frames));

    AudioBusBuffers in_bufs[16], out_bufs[16];
    int32 n_in = int32(std::min<size_t>(h->inputs.size(), 16));
    int32 n_out = int32(std::min<size_t>(h->outputs.size(), 16));
    for (int32 i = 0; i < n_in; ++i)
        in_bufs[i] = h->inputs[size_t(i)].buffers;
    for (int32 i = 0; i < n_out; ++i)
        out_bufs[i] = h->outputs[size_t(i)].buffers;

    auto& ctx = h->context;
    ctx.state = ProcessContext::kTempoValid | ProcessContext::kTimeSigValid |
                ProcessContext::kProjectTimeMusicValid | ProcessContext::kBarPositionValid |
                ProcessContext::kContTimeValid | (t->playing ? ProcessContext::kPlaying : 0);
    ctx.sampleRate = h->sample_rate;
    ctx.projectTimeSamples = t->frame;
    ctx.continousTimeSamples = h->continuous;
    ctx.projectTimeMusic = t->beats;
    ctx.barPositionMusic = t->bar_start_beats;
    ctx.tempo = t->tempo;
    ctx.timeSigNumerator = t->num;
    ctx.timeSigDenominator = t->den;

    ProcessData data;
    data.processMode = offline ? kOffline : kRealtime;
    data.symbolicSampleSize = kSample32;
    data.numSamples = frames;
    data.numInputs = n_in;
    data.numOutputs = n_out;
    data.inputs = n_in ? in_bufs : nullptr;
    data.outputs = n_out ? out_bufs : nullptr;
    data.inputParameterChanges = &h->in_changes;
    data.outputParameterChanges = &h->out_changes;
    data.inputEvents = h->has_event_input ? &h->events : nullptr;
    data.outputEvents = nullptr;
    data.processContext = &ctx;
    tresult r = h->processor->process(data);
    h->continuous += frames;

    // Parameters the processor changed itself go to the controller (main).
    h->from_audio.transferChangesFrom(h->out_changes);

    if (r != kResultOk && r != kResultFalse) {
        std::memset(out_l, 0, sizeof(float) * size_t(frames));
        std::memset(out_r, 0, sizeof(float) * size_t(frames));
        return;
    }
    if (h->outputs.empty() || h->outputs[0].channels.empty()) {
        std::memcpy(out_l, in_l, sizeof(float) * size_t(frames));
        std::memcpy(out_r, in_r, sizeof(float) * size_t(frames));
        return;
    }
    auto& o = h->outputs[0].channels;
    std::memcpy(out_l, o[0].data(), sizeof(float) * size_t(frames));
    std::memcpy(out_r, (o.size() > 1 ? o[1] : o[0]).data(), sizeof(float) * size_t(frames));
}

// Applies queued parameters with no audio (VST3's "flush": a process call
// with zero samples and no buffers).
void cdaw_vst3_flush(cdaw_vst3* h) {
    if (!h->active)
        return;
    h->in_changes.clearQueue();
    h->to_audio.transferChangesTo(h->in_changes);
    if (h->in_changes.getParameterCount() == 0)
        return;
    h->out_changes.clearQueue();
    ProcessData data;
    data.processMode = kRealtime;
    data.symbolicSampleSize = kSample32;
    data.numSamples = 0;
    data.inputParameterChanges = &h->in_changes;
    data.outputParameterChanges = &h->out_changes;
    h->processor->process(data);
    h->from_audio.transferChangesFrom(h->out_changes);
}

void cdaw_vst3_stop_processing(cdaw_vst3* h) {
    if (h->processing) {
        h->processor->setProcessing(false);
        h->processing = false;
    }
}

uint32_t cdaw_vst3_latency(cdaw_vst3* h) { return h->latency; }

int cdaw_vst3_poll(cdaw_vst3* h, cdaw_vst3_out_t* out) {
    // Output parameter changes from the processor first: they must reach
    // the controller (and so the editor) on this thread.
    ParamID id;
    ParamValue value;
    int32 offset;
    if (h->from_audio.getNextChange(id, value, offset)) {
        if (h->controller)
            h->controller->setParamNormalized(id, value);
        *out = {kOutParam, id, value, 0, 0};
        return 1;
    }
    std::lock_guard<std::mutex> lock(h->out_mutex);
    if (h->out.empty())
        return 0;
    *out = h->out.front();
    h->out.pop_front();
    return 1;
}

int cdaw_vst3_editor_create(cdaw_vst3* h, const char* platform, int* w, int* hgt, int* resizable) {
    if (!h->controller)
        return 0;
    if (h->view)
        return 1;
    h->view = owned(h->controller->createView(ViewType::kEditor));
    if (!h->view)
        return 0;
    if (h->view->isPlatformTypeSupported(platform) != kResultTrue) {
        h->view = nullptr;
        return 0;
    }
    h->view->setFrame(h->frame);
    ViewRect r{};
    if (h->view->getSize(&r) != kResultOk || r.getWidth() <= 0)
        r = ViewRect(0, 0, 640, 400);
    *w = r.getWidth();
    *hgt = r.getHeight();
    *resizable = h->view->canResize() == kResultTrue ? 1 : 0;
    return 1;
}

int cdaw_vst3_editor_attach(cdaw_vst3* h, void* parent, const char* platform) {
    if (!h->view)
        return 0;
    return h->view->attached(parent, platform) == kResultOk ? 1 : 0;
}

void cdaw_vst3_editor_resized(cdaw_vst3* h, int* w, int* hgt) {
    if (!h->view)
        return;
    ViewRect r(0, 0, *w, *hgt);
    if (h->view->canResize() == kResultTrue) {
        h->view->checkSizeConstraint(&r);
        h->view->onSize(&r);
    } else {
        h->view->getSize(&r);
    }
    *w = r.getWidth();
    *hgt = r.getHeight();
}

void cdaw_vst3_editor_close(cdaw_vst3* h) {
    if (!h->view)
        return;
    h->view->removed();
    h->view->setFrame(nullptr);
    h->view = nullptr;
}

void cdaw_vst3_destroy(cdaw_vst3* h) {
    cdaw_vst3_editor_close(h);
    if (h->processing)
        h->processor->setProcessing(false);
    if (h->active)
        h->component->setActive(false);
    if (h->component_cp && h->controller_cp) {
        h->component_cp->disconnect(h->controller_cp);
        h->controller_cp->disconnect(h->component_cp);
    }
    if (h->controller) {
        h->controller->setComponentHandler(nullptr);
        if (h->separate_controller)
            h->controller->terminate();
    }
    h->component->terminate();
    h->component_cp = nullptr;
    h->controller_cp = nullptr;
    h->view = nullptr;
    h->controller = nullptr;
    h->processor = nullptr;
    h->component = nullptr;
    delete h;
}

} // extern "C"
