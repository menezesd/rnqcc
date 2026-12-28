#include <stdio.h>
typedef struct{_Complex long double z;int k;}S2;
typedef _Complex long double C;
__attribute__((noinline)) C f1(C x,int k){S2 s={x,k};return s.z;}
__attribute__((noinline)) C f2(C x,int k){S2 s={x,k};return s.z*s.k;}
__attribute__((noinline)) S2 f3(C x,int k){S2 s={x,k};return s;}
__attribute__((noinline)) C f4(S2 s,C y){return s.z+y;}
__attribute__((noinline)) S2 f5(S2 s,C y){s.z*=y;s.k++;return s;}
#define P(e) do{C r=e;printf("%s %Lg %Lg\n",#e,__real__ r,__imag__ r);}while(0)
int main(){C x=2+3.0Li,y=1-1.0Li;S2 s={x,4};P(f1(x,2));P(f2(x,2));P(f3(x,2).z);P(f3(x,2).k);P(f4(s,y));P(f5(s,y).z);P(f5(s,y).k);}
