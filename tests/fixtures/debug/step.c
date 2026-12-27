struct node { int key; struct node *next; };
struct node head = { 20, 0 };

int compute(int n) {
    struct node here = { n, &head };
    struct node *ptr = &here;
    int arr[3] = { 124, 672, 1 };
    int value = n * 3;
    value += 2;
    return value;
}
int main(void) {
    int result = compute(14);
    return result;
}
