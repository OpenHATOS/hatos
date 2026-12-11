/* SPDX-License-Identifier: MIT */
#include <errno.h>
#include <fcntl.h>
#include <gst/base/gstbasesink.h>
#include <unistd.h>

#define PACKAGE "hatos-pcm"
#define PCM_DEVICE "/dev/hatos-pcm"

typedef struct {
    GstBaseSink parent;
    int fd;
} HatosPcmSink;

typedef GstBaseSinkClass HatosPcmSinkClass;
G_DEFINE_TYPE(HatosPcmSink, hatos_pcm_sink, GST_TYPE_BASE_SINK)

static GstStaticPadTemplate sink_pad = GST_STATIC_PAD_TEMPLATE(
    "sink", GST_PAD_SINK, GST_PAD_ALWAYS,
    GST_STATIC_CAPS("audio/x-raw, format=(string)S16LE, "
                    "layout=(string)interleaved, rate=(int)48000, channels=(int)2"));

static void close_pcm(HatosPcmSink *sink)
{
    if (sink->fd >= 0) {
        close(sink->fd);
        sink->fd = -1;
    }
}

static GstStateChangeReturn change_state(GstElement *element, GstStateChange change)
{
    HatosPcmSink *sink = (HatosPcmSink *)element;
    if (change == GST_STATE_CHANGE_NULL_TO_READY) {
        sink->fd = open(PCM_DEVICE, O_WRONLY | O_CLOEXEC);
        if (sink->fd < 0) {
            GST_ELEMENT_ERROR(element, RESOURCE, OPEN_WRITE,
                              ("Could not open %s", PCM_DEVICE),
                              ("%s", g_strerror(errno)));
            return GST_STATE_CHANGE_FAILURE;
        }
    }

    GstStateChangeReturn state =
        GST_ELEMENT_CLASS(hatos_pcm_sink_parent_class)->change_state(element, change);
    if (change == GST_STATE_CHANGE_READY_TO_NULL ||
        (change == GST_STATE_CHANGE_NULL_TO_READY && state == GST_STATE_CHANGE_FAILURE)) {
        close_pcm(sink);
    }
    return state;
}

static GstFlowReturn render(GstBaseSink *base, GstBuffer *buffer)
{
    HatosPcmSink *sink = (HatosPcmSink *)base;
    GstMapInfo map;
    if (!gst_buffer_map(buffer, &map, GST_MAP_READ)) {
        return GST_FLOW_ERROR;
    }
    gsize offset = 0;
    while (offset < map.size) {
        ssize_t count = write(sink->fd, map.data + offset, map.size - offset);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            int error = count < 0 ? errno : EIO;
            gst_buffer_unmap(buffer, &map);
            GST_ELEMENT_ERROR(base, RESOURCE, WRITE, ("HATOS PCM write failed"),
                              ("%s", g_strerror(error)));
            return GST_FLOW_ERROR;
        }
        offset += (gsize)count;
    }
    gst_buffer_unmap(buffer, &map);
    return GST_FLOW_OK;
}

static void finalize(GObject *object)
{
    close_pcm((HatosPcmSink *)object);
    G_OBJECT_CLASS(hatos_pcm_sink_parent_class)->finalize(object);
}

static void hatos_pcm_sink_class_init(HatosPcmSinkClass *klass)
{
    GstElementClass *element = GST_ELEMENT_CLASS(klass);
    G_OBJECT_CLASS(klass)->finalize = finalize;
    element->change_state = change_state;
    GST_BASE_SINK_CLASS(klass)->render = render;
    gst_element_class_add_static_pad_template(element, &sink_pad);
    gst_element_class_set_static_metadata(element, "HATOS PCM playback", "Sink/Audio",
                                          "Play samples on the HATOS VirtIO sound device", "HATOS");
}

static void hatos_pcm_sink_init(HatosPcmSink *sink)
{
    sink->fd = -1;
}

static gboolean plugin_init(GstPlugin *plugin)
{
    return gst_element_register(plugin, "hatospcmsink", GST_RANK_PRIMARY,
                                hatos_pcm_sink_get_type());
}

GST_PLUGIN_DEFINE(GST_VERSION_MAJOR, GST_VERSION_MINOR, hatospcm,
                  "HATOS PCM playback", plugin_init, "0.1.0", "MIT/X11",
                  PACKAGE, "https://github.com/OpenHATOS/hatos")
