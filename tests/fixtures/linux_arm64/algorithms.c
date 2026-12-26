// Freestanding Clang caller for Linux lib/{sort,list_sort,bsearch}.c.
typedef unsigned long size_t;
typedef int (*cmp_fn)(const void *, const void *);
extern void sort(void *, size_t, size_t, cmp_fn, void (*)(void *, void *, int));
extern void *bsearch(const void *, const void *, size_t, size_t, cmp_fn);

struct list_head { struct list_head *next, *prev; };
struct item { struct list_head link; int key, index; };
extern void list_sort(void *, struct list_head *,
                      int (*)(void *, const struct list_head *, const struct list_head *));

static int compare(const void *a, const void *b) {
    return *(const int *)a - *(const int *)b;
}

static int compare_nodes(void *ctx, const struct list_head *a, const struct list_head *b) {
    ++*(int *)ctx;
    return ((const struct item *)a)->key - ((const struct item *)b)->key;
}

int main(void) {
    enum { N = 257 };
    int values[N];
    struct item nodes[N];
    struct list_head head = { &head, &head };
    for (int i = 0; i < N; ++i) {
        values[i] = (i * 73) % N;
        nodes[i].index = i;
        nodes[i].key = values[i] % 13;
        nodes[i].link.prev = head.prev;
        nodes[i].link.next = &head;
        head.prev->next = &nodes[i].link;
        head.prev = &nodes[i].link;
    }
    sort(values, N, sizeof(int), compare, 0);
    for (int i = 0; i < N; ++i) {
        if (values[i] != i) return 1;
        if (bsearch(&i, values, N, sizeof(int), compare) != &values[i]) return 2;
    }
    int missing = -1;
    if (bsearch(&missing, values, N, sizeof(int), compare)) return 3;

    int calls = 0, last_key = -1, last_index = -1;
    list_sort(&calls, &head, compare_nodes);
    struct list_head *prev = &head;
    for (int i = 0; i < N; ++i) {
        struct list_head *link = prev->next;
        if (link == &head || link->prev != prev) return 4;
        struct item *node = (struct item *)link;
        if (node->key < last_key) return 5;
        if (node->key == last_key && node->index <= last_index) return 6;
        last_key = node->key;
        last_index = node->index;
        prev = link;
    }
    return (!calls || prev->next != &head || head.prev != prev) ? 7 : 0;
}
