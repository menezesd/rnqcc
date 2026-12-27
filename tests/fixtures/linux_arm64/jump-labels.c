// Relative jump-table entries with positive, zero and negative addends.
struct static_key { long v; };
struct record { int id; struct static_key key; };
extern struct record table[3];
extern struct static_key toggle;
static __inline__ __attribute__((always_inline)) _Bool test_key(struct static_key *const key, const _Bool branch) {
    asm volatile goto ("1: b %l[yes]\n\t"
            ".pushsection __jump_table, \"aw\"\n\t"
            ".align 3\n\t.long 1b - ., %l[yes] - .\n\t"
            ".quad %c0 - .\n\t.popsection\n"
            : : "i"(&((char *)key)[branch]) : : yes);
    return 0;
yes:
    return 1;
}
static inline int enabled(struct record *rec) { return test_key(&rec->key, 1); }
int check(void) {
    asm goto ("1: nop\n\t.pushsection __jump_table, \"aw\"\n\t"
              ".align 3\n\t.long 1b - ., %l1 - .\n\t"
              ".quad %c[key] - .\n\t.popsection\n"
              : : [key] "i"((char *)&toggle - 4) : : done);
    return enabled(&table[2]) + test_key(&toggle, 0) + test_key(&toggle, 1);
done: return 0;
}
