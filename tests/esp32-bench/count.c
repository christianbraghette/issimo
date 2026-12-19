/* QEMU plugin: counts the instructions of CPU 0 between the markers `or a14, a14, a14`,
 * which do nothing and are never created by a compiler. Prints one line for every second marker. */
#include <inttypes.h>
#include <stdio.h>
#include <string.h>
#include <qemu-plugin.h>

QEMU_PLUGIN_EXPORT int qemu_plugin_version = QEMU_PLUGIN_VERSION;

static struct qemu_plugin_scoreboard *counts;
static uint64_t start;
static int running;

static void marker(unsigned int cpu, void *data)
{
    uint64_t now = qemu_plugin_u64_get(qemu_plugin_scoreboard_u64(counts), 0);
    if (cpu != 0) {
        return;
    }
    if (running) {
        fprintf(stderr, "COUNT %" PRIu64 "\n", now - start);
    }
    running = !running;
    start = now;
}

static void translate(qemu_plugin_id_t id, struct qemu_plugin_tb *tb)
{
    static const uint8_t code[3] = {0xe0, 0xee, 0x20};
    size_t n = qemu_plugin_tb_n_insns(tb);
    for (size_t i = 0; i < n; i++) {
        struct qemu_plugin_insn *insn = qemu_plugin_tb_get_insn(tb, i);
        uint8_t bytes[4] = {0};
        qemu_plugin_register_vcpu_insn_exec_inline_per_vcpu(
            insn, QEMU_PLUGIN_INLINE_ADD_U64, qemu_plugin_scoreboard_u64(counts), 1);
        if (qemu_plugin_insn_size(insn) == 3) {
            qemu_plugin_insn_data(insn, bytes, 3);
            if (!memcmp(bytes, code, 3)) {
                qemu_plugin_register_vcpu_insn_exec_cb(insn, marker, QEMU_PLUGIN_CB_NO_REGS, NULL);
            }
        }
    }
}

QEMU_PLUGIN_EXPORT int qemu_plugin_install(qemu_plugin_id_t id, const qemu_info_t *info,
                                           int argc, char **argv)
{
    counts = qemu_plugin_scoreboard_new(sizeof(uint64_t));
    qemu_plugin_register_vcpu_tb_trans_cb(id, translate);
    return 0;
}
