/*
 * FEC test-vector generator for ados-wfb-engine.
 *
 * Links the vendored zfex encoder/decoder (vendor/wfb-ng/src/zfex.c) and
 * prints JSON with, for each (k, n) code: the primary blocks, the parity
 * blocks zfex produces, and the primary blocks zfex recovers for a set of
 * erasure patterns. Block content is a fixed xorshift sequence, so the output
 * is reproducible. Not built by cargo; see README.md in this directory.
 */

#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "zfex.h"

#define MAX_N 16
#define MAX_SZ 128

typedef struct {
    unsigned k;
    unsigned n;
    size_t sz;
    /* Each pattern lists the erased primary blocks, then the parity blocks
     * that stand in for them, in order. */
    unsigned n_patterns;
    unsigned erased[4][4];
    unsigned parity[4][4];
    unsigned n_erased[4];
} code_case_t;

static _Alignas(16) uint8_t blocks[MAX_N][MAX_SZ];
static _Alignas(16) uint8_t recovered[MAX_N][MAX_SZ];

static uint32_t rng_state = 0x2545F491u;

static uint8_t next_byte(void)
{
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 17;
    rng_state ^= rng_state << 5;
    return (uint8_t)(rng_state & 0xff);
}

static void print_hex(const uint8_t *buf, size_t len)
{
    putchar('"');
    for (size_t i = 0; i < len; i++) {
        printf("%02x", buf[i]);
    }
    putchar('"');
}

static int run_case(const code_case_t *c, int last)
{
    fec_t *fec = NULL;
    if (fec_new((uint16_t)c->k, (uint16_t)c->n, &fec) != ZFEX_SC_OK) {
        return 1;
    }

    for (unsigned i = 0; i < c->k; i++) {
        for (size_t j = 0; j < c->sz; j++) {
            blocks[i][j] = next_byte();
        }
    }

    const uint8_t *in[MAX_N];
    uint8_t *out[MAX_N];
    for (unsigned i = 0; i < c->k; i++) {
        in[i] = blocks[i];
    }
    for (unsigned i = c->k; i < c->n; i++) {
        out[i - c->k] = blocks[i];
    }
    if (fec_encode_simd(fec, in, out, c->sz) != ZFEX_SC_OK) {
        return 1;
    }

    printf("    {\"k\": %u, \"n\": %u, \"sz\": %zu,\n", c->k, c->n, c->sz);
    printf("     \"blocks\": [");
    for (unsigned i = 0; i < c->n; i++) {
        printf(i ? ",\n                " : "");
        print_hex(blocks[i], c->sz);
    }
    printf("],\n     \"decodes\": [");

    for (unsigned p = 0; p < c->n_patterns; p++) {
        const uint8_t *dec_in[MAX_N];
        uint8_t *dec_out[MAX_N];
        unsigned index[MAX_N];
        unsigned next_parity = 0;
        unsigned n_out = 0;

        for (unsigned i = 0; i < c->k; i++) {
            int erased = 0;
            for (unsigned e = 0; e < c->n_erased[p]; e++) {
                if (c->erased[p][e] == i) {
                    erased = 1;
                }
            }
            if (erased) {
                unsigned j = c->parity[p][next_parity++];
                dec_in[i] = blocks[j];
                index[i] = j;
                memset(recovered[n_out], 0, c->sz);
                dec_out[n_out] = recovered[n_out];
                n_out++;
            } else {
                dec_in[i] = blocks[i];
                index[i] = i;
            }
        }

        printf(p ? ",\n                 " : "");
        printf("{\"index\": [");
        for (unsigned i = 0; i < c->k; i++) {
            printf(i ? ", %u" : "%u", index[i]);
        }
        printf("]");

        if (fec_decode_simd(fec, dec_in, dec_out, index, c->sz) != ZFEX_SC_OK) {
            return 1;
        }

        printf(", \"recovered\": [");
        for (unsigned e = 0; e < c->n_erased[p]; e++) {
            printf(e ? ", " : "");
            printf("{\"block\": %u, \"data\": ", c->erased[p][e]);
            print_hex(recovered[e], c->sz);
            printf("}");
        }
        printf("]}");
    }
    printf("]}%s\n", last ? "" : ",");

    fec_free(fec);
    return 0;
}

int main(void)
{
    /* Erased primaries are listed in ascending order so recovered[e] lines
     * up with erased[e] (zfex emits outputs in primary-index order). */
    static const code_case_t cases[] = {
        { .k = 1, .n = 2, .sz = 48, .n_patterns = 1,
          .erased = {{0}}, .parity = {{1}}, .n_erased = {1} },
        { .k = 8, .n = 12, .sz = 64, .n_patterns = 4,
          .erased = {{0}, {7}, {0, 1, 2, 3}, {2, 5, 6, 7}},
          .parity = {{8}, {11}, {8, 9, 10, 11}, {11, 10, 9, 8}},
          .n_erased = {1, 1, 4, 4} },
        { .k = 8, .n = 10, .sz = 80, .n_patterns = 3,
          .erased = {{6}, {0, 7}, {3, 4}},
          .parity = {{9}, {8, 9}, {9, 8}},
          .n_erased = {1, 2, 2} },
    };
    const unsigned n_cases = sizeof(cases) / sizeof(cases[0]);

    printf("{\n  \"generator\": \"tools/gen-vectors/gen_fec.c\",\n  \"codes\": [\n");
    for (unsigned i = 0; i < n_cases; i++) {
        if (run_case(&cases[i], i + 1 == n_cases) != 0) {
            fprintf(stderr, "zfex call failed for k=%u n=%u\n", cases[i].k, cases[i].n);
            return 1;
        }
    }
    printf("  ]\n}\n");
    return 0;
}
