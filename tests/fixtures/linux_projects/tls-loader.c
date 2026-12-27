/* The DSO is loaded after worker creation so its TLS must be allocated lazily. */
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>

enum { workers = 4 };
static pthread_barrier_t start;
static int (*update)(int, int);

static void *run(void *arg) {
    int increment = *(int *)arg;
    pthread_barrier_wait(&start);
    for (int i = 0; i < 200; ++i) {
        int before = 40 + increment * i;
        if (update(increment, before) != before + increment)
            return arg;
    }
    return NULL;
}

int main(int argc, char **argv) {
    int ids[workers];
    pthread_t threads[workers];
    if (argc != 2 || pthread_barrier_init(&start, NULL, workers + 1))
        return 1;
    for (int i = 0; i < workers; ++i) {
        ids[i] = i + 1;
        if (pthread_create(&threads[i], NULL, run, &ids[i]))
            return 2;
    }
    void *module = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!module || !(update = dlsym(module, "update"))) {
        fprintf(stderr, "%s\n", dlerror());
        return 3;
    }
    pthread_barrier_wait(&start);
    for (int i = 0; i < workers; ++i) {
        void *failure;
        if (pthread_join(threads[i], &failure) || failure)
            return 4;
    }
    if (update(2, 40) != 42)
        return 5;
    pthread_barrier_destroy(&start);
    return dlclose(module) != 0;
}
