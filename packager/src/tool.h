/*
 * `--tool` command line of the packager binary: the QML front-end runs the
 * same executable with this mode in a child process and reads JSON lines.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_TOOL_H
#define PENGUDROID_PACKAGER_TOOL_H

#include <QJsonObject>
#include <QStringList>

namespace Tool {

/** Runs the tool: `argv[0]` is the program, `argv[1..]` the command line
 *  without the leading `--tool`. */
int run(int argc, char *argv[]);

/** Prints one compact JSON object per line to stdout. */
void emitJson(const QJsonObject &object);

} // namespace Tool

#endif // PENGUDROID_PACKAGER_TOOL_H
