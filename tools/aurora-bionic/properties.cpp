// Build-time tool only. Uses AOSP's own property writer, not a local
// serialization of prop_area or a replacement for the Bionic reader.
#include <stdio.h>
#include <string.h>
#include <system_properties/prop_area.h>

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    prop_area* area = prop_area::map_prop_area_rw(argv[1], nullptr, nullptr);
    if (!area) {
        perror("create property area");
        return 1;
    }
    char line[1024];
    while (fgets(line, sizeof(line), stdin)) {
        char* sep = strchr(line, '=');
        char* end = strchr(line, '\n');
        if (!sep || !end || sep == line) return 2;
        *end = *sep = '\0';
        const char* value = sep + 1;
        if (area->find(line) || !area->add(line, strlen(line), value, strlen(value))) {
            fprintf(stderr, "cannot add property %s\n", line);
            return 1;
        }
    }
    prop_area::unmap_prop_area(&area);
    return ferror(stdin) ? 1 : 0;
}
