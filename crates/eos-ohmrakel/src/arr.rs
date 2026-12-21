//! Kleine Felder in Zeilenordnung wie NumPy (C-Ordnung).
use std::ops::{Index, IndexMut};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arr2<T> {
    pub rows: usize,
    pub cols: usize,
    pub data: Vec<T>,
}

impl<T: Clone> Arr2<T> {
    pub fn filled(rows: usize, cols: usize, value: T) -> Self {
        Self { rows, cols, data: vec![value; rows * cols] }
    }
    /// Zeilen gleicher Länge; `cols` gilt auch ohne Zeilen.
    pub fn from_rows(rows: &[Vec<T>], cols: usize) -> Self {
        let mut data = Vec::with_capacity(rows.len() * cols);
        for row in rows {
            assert_eq!(row.len(), cols);
            data.extend_from_slice(row);
        }
        Self { rows: rows.len(), cols, data }
    }
}

impl<T> Arr2<T> {
    pub fn row(&self, i: usize) -> &[T] {
        &self.data[i * self.cols..(i + 1) * self.cols]
    }
    pub fn row_mut(&mut self, i: usize) -> &mut [T] {
        &mut self.data[i * self.cols..(i + 1) * self.cols]
    }
}

impl<T> Index<(usize, usize)> for Arr2<T> {
    type Output = T;
    #[inline]
    fn index(&self, (i, j): (usize, usize)) -> &T {
        debug_assert!(j < self.cols);
        &self.data[i * self.cols + j]
    }
}

impl<T> IndexMut<(usize, usize)> for Arr2<T> {
    #[inline]
    fn index_mut(&mut self, (i, j): (usize, usize)) -> &mut T {
        debug_assert!(j < self.cols);
        &mut self.data[i * self.cols + j]
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arr3<T> {
    pub dims: [usize; 3],
    pub data: Vec<T>,
}

impl<T: Clone> Arr3<T> {
    pub fn filled(a: usize, b: usize, c: usize, value: T) -> Self {
        Self { dims: [a, b, c], data: vec![value; a * b * c] }
    }
}

impl<T> Index<(usize, usize, usize)> for Arr3<T> {
    type Output = T;
    #[inline]
    fn index(&self, (i, j, k): (usize, usize, usize)) -> &T {
        debug_assert!(j < self.dims[1] && k < self.dims[2]);
        &self.data[(i * self.dims[1] + j) * self.dims[2] + k]
    }
}

impl<T> IndexMut<(usize, usize, usize)> for Arr3<T> {
    #[inline]
    fn index_mut(&mut self, (i, j, k): (usize, usize, usize)) -> &mut T {
        debug_assert!(j < self.dims[1] && k < self.dims[2]);
        &mut self.data[(i * self.dims[1] + j) * self.dims[2] + k]
    }
}
