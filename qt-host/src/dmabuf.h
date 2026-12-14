/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#ifndef QTHOST_DMABUF_H
#define QTHOST_DMABUF_H

struct GuestFrame;

// Called on the Qt scene-graph thread. Returns an owned GL texture or zero.
unsigned importDmabufTexture(const GuestFrame &frame);

#endif
