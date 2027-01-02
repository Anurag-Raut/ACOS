/**
 * JVMTI agent of `raydo session reload`, loaded into a Guest App Process only on
 * the first reload. `HotReload.java` attaches it while a method trace holds ART
 * in its debuggable state, then calls `init` and `redefine`.
 */
#include <dlfcn.h>
#include <elf.h>
#include <jni.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/** JVMTI function numbers of the JVM TI 1.2 table (1-based). */
enum {
  kDeallocate = 47,
  kRedefineClasses = 87,
  kGetExtensionFunctions = 124,
  kGetErrorName = 128,
  kAddCapabilities = 142,
};

/** `jvmtiCapabilities.can_redefine_classes` is bit 9. */
#define CAN_REDEFINE_CLASSES (1u << 9)
#define JVMTI_VERSION_1_2 0x30010200

typedef struct {
  jclass klass;
  jint size;
  const unsigned char *bytes;
} ClassDefinition;

typedef struct {
  jint (*func)(void *, ...);
  char *id;
  char *description;
  jint param_count;
  void *params;
  jint error_count;
  jint *errors;
} ExtensionFunction;

typedef jint (*RedefineFn)(void *, jint, const ClassDefinition *);

static void **ti;
static RedefineFn structural_redefine;
static jint (*last_error)(void *, ...);
static jint (*clear_last_error)(void *, ...);

#define TI(index, type) ((type)((void **)*ti)[(index) - 1])

static void ti_free(void *memory) {
  if (memory) TI(kDeallocate, jint (*)(void *, void *))(ti, memory);
}

/** The text of a JVMTI failure: the error name and the last message ART kept. */
static jstring failure(JNIEnv *env, const char *what, jint error) {
  char *name = NULL;
  char *detail = NULL;
  TI(kGetErrorName, jint (*)(void *, jint, char **))(ti, error, &name);
  if (last_error) last_error(ti, &detail);
  char text[2048];
  snprintf(text, sizeof text, "%s: %s (%d)%s%s", what, name ? name : "JVMTI error", error,
           detail ? ": " : "", detail ? detail : "");
  ti_free(name);
  ti_free(detail);
  return (*env)->NewStringUTF(env, text);
}

/**
 * Address of a dynamic symbol in the library that contains `inside`. The linker
 * namespace of an app hides `libart.so` from `dlopen`, so this reads the
 * symbol table of the mapped library.
 */
static void *symbol_of(const void *inside, const char *name) {
  Dl_info info;
  if (!dladdr(inside, &info)) return NULL;
  const uint8_t *base = info.dli_fbase;
  const Elf64_Ehdr *header = info.dli_fbase;
  const Elf64_Phdr *segments = (const Elf64_Phdr *)(base + header->e_phoff);
  const Elf64_Dyn *dynamic = NULL;
  for (int i = 0; i < header->e_phnum; i++) {
    if (segments[i].p_type == PT_DYNAMIC) dynamic = (const Elf64_Dyn *)(base + segments[i].p_vaddr);
  }
  const Elf64_Sym *symbols = NULL;
  const char *names = NULL;
  size_t names_size = 0;
  for (; dynamic && dynamic->d_tag != DT_NULL; dynamic++) {
    if (dynamic->d_tag == DT_SYMTAB) symbols = (const Elf64_Sym *)(base + dynamic->d_un.d_ptr);
    if (dynamic->d_tag == DT_STRTAB) names = (const char *)(base + dynamic->d_un.d_ptr);
    if (dynamic->d_tag == DT_STRSZ) names_size = dynamic->d_un.d_val;
  }
  if (!symbols || (const char *)symbols >= names) return NULL;
  for (const Elf64_Sym *symbol = symbols; (const char *)(symbol + 1) <= names; symbol++) {
    if (symbol->st_name && symbol->st_name < names_size && symbol->st_value &&
        !strcmp(names + symbol->st_name, name)) {
      return (void *)(base + symbol->st_value);
    }
  }
  return NULL;
}

/**
 * ART redefines structurally only when JNI ids are indices, a mode it selects
 * at start. `Runtime::SetJniIdType` accepts the change only from the swapable
 * mode, so this sets that mode first. Ids that native code already holds stay
 * valid: ART decodes an even id as a pointer in the index mode too. The field
 * offset comes from the `cmpl $2, offset(%rdi)` in `SetJniIdType` itself.
 */
static const char *use_index_jni_ids(const void *art, uint8_t *runtime) {
  const uint8_t *code = symbol_of(art, "_ZN3art7Runtime12SetJniIdTypeENS_9JniIdTypeE");
  if (!code) return "libart.so has no Runtime::SetJniIdType";
  for (int i = 0; i < 64; i++) {
    if (code[i] != 0x83 || code[i + 1] != 0xbf || code[i + 6] != 2) continue;
    int32_t offset;
    memcpy(&offset, code + i + 2, sizeof offset);
    int32_t *type = (int32_t *)(runtime + offset);
    if (*type == 1) return NULL;
    if (*type != 0 && *type != 2) return "unknown JNI id type in libart.so";
    *type = 2;
    ((void (*)(void *, int))code)(runtime, 1);
    return NULL;
  }
  return "Runtime::SetJniIdType of this libart.so is not known";
}

JNIEXPORT jint JNICALL Agent_OnAttach(JavaVM *vm, char *options, void *reserved) {
  return 0;
}

/**
 * Allow this process to attach an agent. ART refuses that in a process that a
 * zygote started without the JDWP flag. Returns an error or null.
 */
JNIEXPORT jstring JNICALL Java_dev_acos_art_HotReload_allowAttach(JNIEnv *env, jclass self) {
  JavaVM *vm;
  (*env)->GetJavaVM(env, &vm);
  void (*set_jdwp_allowed)(jboolean) =
      symbol_of((*vm)->GetEnv, "_ZN3art3Dbg14SetJdwpAllowedEb");
  if (!set_jdwp_allowed) {
    return (*env)->NewStringUTF(env, "libart.so has no Dbg::SetJdwpAllowed");
  }
  set_jdwp_allowed(JNI_TRUE);
  return NULL;
}

/** Keep ART debuggable and open the JVMTI environment. Returns an error or null. */
JNIEXPORT jstring JNICALL Java_dev_acos_art_HotReload_init(JNIEnv *env, jclass self) {
  if (ti) return NULL;
  JavaVM *vm;
  (*env)->GetJavaVM(env, &vm);
  const void *art = (*vm)->GetEnv;
  void **instance = symbol_of(art, "_ZN3art7Runtime9instance_E");
  void (*set_debug_state)(void *, int) =
      symbol_of(art, "_ZN3art7Runtime20SetRuntimeDebugStateENS0_17RuntimeDebugStateE");
  if (!instance || !*instance || !set_debug_state) {
    return (*env)->NewStringUTF(env, "libart.so has no Runtime::SetRuntimeDebugState");
  }
  const char *ids = use_index_jni_ids(art, *instance);
  if (ids) return (*env)->NewStringUTF(env, ids);
  set_debug_state(*instance, 2);
  void **fresh = NULL;
  if ((*vm)->GetEnv(vm, (void **)&fresh, JVMTI_VERSION_1_2) != JNI_OK) {
    return (*env)->NewStringUTF(env, "ART gives no JVMTI environment");
  }
  ti = fresh;
  uint32_t capabilities[4] = {CAN_REDEFINE_CLASSES};
  jint error = TI(kAddCapabilities, jint (*)(void *, const void *))(ti, capabilities);
  if (error) {
    jstring text = failure(env, "AddCapabilities", error);
    ti = NULL;
    return text;
  }
  jint count = 0;
  ExtensionFunction *functions = NULL;
  TI(kGetExtensionFunctions, jint (*)(void *, jint *, ExtensionFunction **))(ti, &count, &functions);
  for (jint i = 0; i < count; i++) {
    if (!strcmp(functions[i].id, "com.android.art.class.structurally_redefine_classes")) {
      structural_redefine = (RedefineFn)functions[i].func;
    } else if (!strcmp(functions[i].id, "com.android.art.misc.get_last_error_message")) {
      last_error = functions[i].func;
    } else if (!strcmp(functions[i].id, "com.android.art.misc.clear_last_error_message")) {
      clear_last_error = functions[i].func;
    }
  }
  return NULL;
}

/**
 * Replace all `classes` in one step with the single-class DEX files in `dex`.
 * ART changes either all of them or none. Returns ART's error text or null.
 */
JNIEXPORT jstring JNICALL Java_dev_acos_art_HotReload_redefine(JNIEnv *env, jclass self,
                                                               jobjectArray classes,
                                                               jobjectArray dex,
                                                               jboolean structural) {
  jint count = (*env)->GetArrayLength(env, classes);
  if (structural && !structural_redefine) {
    return (*env)->NewStringUTF(env, "ART gives no structural class redefinition");
  }
  ClassDefinition definitions[count];
  jobject buffers[count];
  if ((*env)->EnsureLocalCapacity(env, 2 * count + 16)) return NULL;
  for (jint i = 0; i < count; i++) {
    buffers[i] = (*env)->GetObjectArrayElement(env, dex, i);
    definitions[i].klass = (*env)->GetObjectArrayElement(env, classes, i);
    definitions[i].size = (jint)(*env)->GetDirectBufferCapacity(env, buffers[i]);
    definitions[i].bytes = (*env)->GetDirectBufferAddress(env, buffers[i]);
  }
  if (clear_last_error) clear_last_error(ti);
  RedefineFn redefine = structural ? structural_redefine : TI(kRedefineClasses, RedefineFn);
  jint error = redefine(ti, count, definitions);
  return error ? failure(env, structural ? "structural redefinition" : "RedefineClasses", error)
               : NULL;
}
