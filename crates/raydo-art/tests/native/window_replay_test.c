/// Native test for the libhwui check in `shim/window_replay.c`. A fake ELF image
/// in memory has the build ID and the function heads of each row of the table.
#include "../../shim/window_replay.c"

#include <sys/mman.h>

enum { IMAGE_SIZE = 0x1000000, NOTE_AT = 0x200 };

static char* fake_libhwui(const struct hwui_abi* abi) {
    char* image = mmap(NULL, IMAGE_SIZE, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (image == MAP_FAILED) exit(2);
    Elf64_Ehdr* elf = (Elf64_Ehdr*)image;
    elf->e_phoff = sizeof(*elf);
    elf->e_phnum = 1;
    Elf64_Phdr* segment = (Elf64_Phdr*)(image + elf->e_phoff);
    segment->p_type = PT_NOTE;
    segment->p_vaddr = NOTE_AT;
    segment->p_memsz = sizeof(Elf64_Nhdr) + 4 + 16;
    Elf64_Nhdr* note = (Elf64_Nhdr*)(image + NOTE_AT);
    note->n_namesz = 4;
    note->n_descsz = 16;
    note->n_type = NT_GNU_BUILD_ID;
    memcpy(note + 1, "GNU", 4);
    for (int i = 0; i < 16; i++) {
        unsigned byte;
        sscanf(abi->build_id + 2 * i, "%2x", &byte);
        ((uint8_t*)(note + 1))[4 + i] = (uint8_t)byte;
    }
#define X(name, symbol) memcpy(image + abi->name.address, &abi->name.head, 8);
    HWUI_FUNCTIONS(X)
#undef X
    return image;
}

static int failures;

static void check(bool ok, const char* what) {
    if (!ok) {
        fprintf(stderr, "FAILED: %s\n", what);
        failures++;
    }
}

int main(void) {
    for (size_t i = 0; i < sizeof(kHwuiAbis) / sizeof(kHwuiAbis[0]); i++) {
        const struct hwui_abi* abi = &kHwuiAbis[i];
        char* image = fake_libhwui(abi);
        uintptr_t base = (uintptr_t)image;
        check(find_abi(base) == abi, "a known build is accepted");
#define X(name, symbol) \
    image[abi->name.address + 7] ^= 1; \
    check(!find_abi(base), "other code is refused at " #name); \
    image[abi->name.address + 7] ^= 1;
        HWUI_FUNCTIONS(X)
#undef X
        image[NOTE_AT + sizeof(Elf64_Nhdr) + 4] ^= 1;
        check(!find_abi(base), "an unknown build ID is refused");
        ((Elf64_Phdr*)(image + sizeof(Elf64_Ehdr)))->p_type = PT_NULL;
        check(!find_abi(base), "a library without a build ID is refused");
        munmap(image, IMAGE_SIZE);
    }
    return failures != 0;
}
